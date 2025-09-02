use std::ffi::OsStr;
use std::iter::once;
use std::os::windows::ffi::OsStrExt;
use std::process::Command;
use std::{fs, io::Read, path::PathBuf, time::{SystemTime, UNIX_EPOCH}};

use get_id::ocr_impl;
use image::{ImageBuffer, Rgba};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::RECT,
        Graphics::Gdi::{
            BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits,
            GetWindowDC, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
            DIB_RGB_COLORS, SRCCOPY,
        },
        UI::WindowsAndMessaging::{FindWindowW, GetClientRect},
    },
};

fn to_wstring(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(once(0)).collect()
}

fn unique_base(name: &str) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    format!("{}_{}", name, now)
}

fn capture_and_ocr(window_name: &str, tesseract_path: &str) -> Result<String, Box<dyn std::error::Error>> {
    let window_name_w = to_wstring(window_name);

    unsafe {
        let hwnd = FindWindowW(None, PCWSTR(window_name_w.as_ptr()))?;
        if hwnd.is_invalid() {
            return Err(format!("Окно '{}' не найдено", window_name).into());
        }

        let hdc_window = GetWindowDC(Some(hwnd));
        if hdc_window.is_invalid() {
            return Err("Не удалось получить DC окна".into());
        }

        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect)?;
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;

        if width <= 0 || height <= 0 {
            ReleaseDC(Some(hwnd), hdc_window);
            return Err("Нулевой или отрицательный размер окна".into());
        }

        let hdc_mem = CreateCompatibleDC(Some(hdc_window));
        if hdc_mem.is_invalid() {
            ReleaseDC(Some(hwnd), hdc_window);
            return Err("CreateCompatibleDC failed".into());
        }

        let hbm = CreateCompatibleBitmap(hdc_window, width, height);
        if hbm.is_invalid() {
            let _ =DeleteDC(hdc_mem);
            ReleaseDC(Some(hwnd), hdc_window);
            return Err("CreateCompatibleBitmap failed".into());
        }

        let old_obj = SelectObject(hdc_mem, hbm.into());
        if old_obj.is_invalid() {
            let _ =DeleteObject(hbm.into());
            let _ =DeleteDC(hdc_mem);
            ReleaseDC(Some(hwnd), hdc_window);
            return Err("SelectObject failed".into());
        }

        let res = BitBlt(
            hdc_mem,
            0,
            0,
            width,
            height,
            Some(hdc_window),
            0,
            0,
            SRCCOPY,
        );

        if res.is_err() {
            SelectObject(hdc_mem, old_obj);
            let _ =DeleteObject(hbm.into());
            let _ =DeleteDC(hdc_mem);
            ReleaseDC(Some(hwnd), hdc_window);
            return Err("BitBlt failed".into());
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [Default::default()],
        };

        let buf_size = (width * height * 4) as usize;
        let mut pixels = vec![0u8; buf_size];

        let lines = GetDIBits(
            hdc_mem,
            hbm,
            0,
            height as u32,
            Some(pixels.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        if lines == 0 {
            let _ =SelectObject(hdc_mem, old_obj);
            let _ =DeleteObject(hbm.into());
            let _ =DeleteDC(hdc_mem);
            ReleaseDC(Some(hwnd), hdc_window);
            return Err("GetDIBits failed".into());
        }

        SelectObject(hdc_mem, old_obj);
        let _ =DeleteObject(hbm.into());
        let _ =DeleteDC(hdc_mem);
        ReleaseDC(Some(hwnd), hdc_window);

        // Конвертация BGRA -> RGBA
        let mut rgba_pixels = Vec::with_capacity(pixels.len());
        for chunk in pixels.chunks(4) {
            let b = chunk[0];
            let g = chunk[1];
            let r = chunk[2];
            let a = chunk[3];
            rgba_pixels.extend_from_slice(&[r, g, b, a]);
        }

        let img: ImageBuffer<Rgba<u8>, _> =
            ImageBuffer::from_raw(width as u32, height as u32, rgba_pixels)
                .ok_or("Failed to create ImageBuffer")?;

        let screenshot_file = PathBuf::from(format!("{}.png", unique_base("rustdesk_screenshot")));
        img.save(&screenshot_file)?;

        let output_base = unique_base("ocr_output");
        let output_txt = format!("{}.txt", &output_base);

        let output = Command::new(tesseract_path)
            .args([screenshot_file.to_string_lossy().as_ref(), &output_base])
            .output()?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            let _ = fs::remove_file(&screenshot_file);
            return Err(format!("Tesseract error: {}", stderr).into());
        }

        let mut file = fs::File::open(&output_txt)?;
        let mut ocr_text = String::new();
        file.read_to_string(&mut ocr_text)?;

        // Очистка временных файлов
        let _ = fs::remove_file(&screenshot_file);
        let _ = fs::remove_file(&output_txt);

        Ok(ocr_text)
    }
}

/// Ищет строку с marker и возвращает число как последовательность цифр (без пробелов).
fn extract_number_at_marker(ocr_text: &str, marker: &str) -> Option<String> {
    let mut lines = ocr_text.lines().map(|l| l.trim());
    while let Some(line) = lines.next() {
        if line.contains(marker) {
            // пробуем взять цифры из той же строки
            let digits_same: String = line.chars().filter(|c| c.is_ascii_digit()).collect();
            if !digits_same.is_empty() {
                return Some(digits_same);
            }
            // иначе ищем следующую непустую строку с цифрами
            for next in lines.by_ref() {
                if next.is_empty() { continue; }
                let digits_next: String = next.chars().filter(|c| c.is_ascii_digit()).collect();
                if !digits_next.is_empty() {
                    return Some(digits_next);
                }
                // если в следующей строке нет цифр, продолжить поиск (вдруг пустые/заголовки)
            }
            return None;
        }
    }
    None
}



fn main() -> Result<(), Box<dyn std::error::Error>> {
    let window_name = "RustDesk";
    let tesseract_path = r"external\Tesseract-OCR\tesseract";

    let recognized = capture_and_ocr(window_name, tesseract_path)?;
    println!("Распознанный текст:\n{}", recognized);

    let marker = "zmulﬂmnapunem.";

    let number = ocr_impl::extract_number_at_marker(&recognized, marker);
    match number {
        Some(n) => println!("Найденное число: {}", n),
        None => println!("Число не найдено"),
    }
    
    let marker = "ooenvmenvle";
    let number2 = ocr_impl::extract_number_at_marker(&recognized, marker);
    match number2 {
        Some(n) => println!("Найденное число: {}", n),
        None => println!("Число не найдено"),
    }

    Ok(())
}
