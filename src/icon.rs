use std::ffi::c_void;
use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{COLORREF, ERROR_SUCCESS};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
    GdiFlush, SelectObject, SetBkMode, SetTextColor, TextOutW, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DIB_RGB_COLORS, FONT_WEIGHT, FW_BOLD, HBITMAP,
    NONANTIALIASED_QUALITY, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, GetSystemMetrics, HICON, ICONINFO, SM_CXSMICON,
};

pub struct Icon(pub HICON);

#[derive(Clone, Copy)]
pub enum Glyph {
    Headphones,
    Charge(u8),
}

impl Drop for Icon {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyIcon(self.0);
        }
    }
}

impl Icon {
    pub fn new(glyph: Glyph) -> Result<Self> {
        let side = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64);
        let pixels = render(glyph, side as usize, light_taskbar())?;
        create_icon(side, &pixels).map(Self)
    }
}

fn render(glyph: Glyph, side: usize, light: bool) -> Result<Vec<u32>> {
    let foreground = if light { 0x141414 } else { 0xffffff };
    let low = if light { 0xa91628 } else { 0xff9898 };
    let pixels = match glyph {
        Glyph::Headphones => rasterize(side, foreground, headphones),
        Glyph::Charge(level) => {
            let font = TextMask::new(&level.to_string(), FW_BOLD)?;
            let three_digits = level >= 100;
            let (top, height, max_width) = if three_digits {
                (0.4, 10.8, 15.0)
            } else {
                (1.9, 12.2, 11.6)
            };
            let width = (font.width as f32 / font.height as f32 * height).min(max_width);
            let left = if three_digits {
                (16.0 - width) / 2.0
            } else {
                (16.0 - width - 4.0) / 2.0
            };
            let color = if level < 5 { low } else { foreground };
            rasterize(side, color, |x, y| {
                font.contains((x - left) / width, (y - top) / height)
                    || if three_digits {
                        percent_mark((x - 6.8) / 0.72, (y - 11.75) / 0.72)
                    } else {
                        percent_mark(x - left - width - 0.6, y - 7.8)
                    }
            })
        }
    };
    Ok(pixels)
}

fn rasterize(side: usize, color: u32, contains: impl Fn(f32, f32) -> bool) -> Vec<u32> {
    let scale = 16.0 / side as f32;
    let mut pixels = Vec::with_capacity(side * side);
    for y in 0..side {
        for x in 0..side {
            let mut coverage = 0;
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = (x as f32 + (sx as f32 + 0.5) / 4.0) * scale;
                    let py = (y as f32 + (sy as f32 + 0.5) / 4.0) * scale;
                    coverage += u32::from(contains(px, py));
                }
            }
            let channel = |shift: u32| (((color >> shift) & 255) * coverage + 8) / 16;
            let alpha = (coverage * 255 + 8) / 16;
            pixels.push(alpha << 24 | channel(16) << 16 | channel(8) << 8 | channel(0));
        }
    }
    pixels
}

fn headphones(x: f32, y: f32) -> bool {
    let band = ((x - 8.0) / 5.9).powi(2) + ((y - 8.3) / 6.1).powi(2);
    if y <= 8.4 && (0.76..=1.28).contains(&band) {
        return true;
    }
    let cup_x = ((x - 8.0).abs() - 4.95).abs();
    let cup_y = (y - 11.3).abs();
    rounded_box(cup_x, cup_y, 2.25, 3.5, 1.4) && !rounded_box(cup_x, cup_y, 0.85, 2.05, 0.48)
}

fn rounded_box(x: f32, y: f32, half_w: f32, half_h: f32, radius: f32) -> bool {
    (x - half_w + radius).max(0.0).powi(2) + (y - half_h + radius).max(0.0).powi(2)
        <= radius.powi(2)
}

fn percent_mark(x: f32, y: f32) -> bool {
    (x - 0.58).powi(2) + (y - 0.68).powi(2) <= 0.50
        || (x - 3.0).powi(2) + (y - 4.75).powi(2) <= 0.50
        || ((0.70..4.8).contains(&y) && (x + (y - 1.0) * 0.65 - 2.94).abs() <= 0.64)
}

struct TextMask {
    pixels: Vec<u8>,
    width: usize,
    height: usize,
}

impl TextMask {
    fn new(label: &str, weight: FONT_WEIGHT) -> Result<Self> {
        const WIDTH: usize = 128;
        const HEIGHT: usize = 64;
        let text: Vec<u16> = label.encode_utf16().collect();
        let (bitmap, raw) = dib(WIDTH as i32, HEIGHT as i32)?;
        let mut buffer = vec![0u32; WIDTH * HEIGHT];
        unsafe {
            raw.write_bytes(0, WIDTH * HEIGHT);
            let font = CreateFontW(
                -46,
                0,
                0,
                0,
                weight.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                NONANTIALIASED_QUALITY,
                0,
                w!("Segoe UI"),
            );
            let dc = CreateCompatibleDC(None);
            let mut drawn = false;
            if !dc.is_invalid() && !font.is_invalid() {
                SelectObject(dc, bitmap.into());
                SelectObject(dc, font.into());
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(0x00ffffff));
                drawn = TextOutW(dc, 1, 0, &text).as_bool();
                let _ = GdiFlush();
                std::ptr::copy_nonoverlapping(raw, buffer.as_mut_ptr(), buffer.len());
            }
            let _ = DeleteDC(dc);
            let _ = DeleteObject(font.into());
            let _ = DeleteObject(bitmap.into());
            if !drawn {
                return Err(Error::from_thread());
            }
        }
        let mut bounds = (WIDTH, HEIGHT, 0, 0);
        for (i, &pixel) in buffer.iter().enumerate() {
            if pixel & 255 != 0 {
                let (x, y) = (i % WIDTH, i / WIDTH);
                bounds = (
                    bounds.0.min(x),
                    bounds.1.min(y),
                    bounds.2.max(x + 1),
                    bounds.3.max(y + 1),
                );
            }
        }
        let (left, top, right, bottom) = bounds;
        if right <= left || bottom <= top {
            return Err(Error::from_thread());
        }
        let mut pixels = Vec::with_capacity((right - left) * (bottom - top));
        for y in top..bottom {
            pixels.extend(
                buffer[y * WIDTH + left..y * WIDTH + right]
                    .iter()
                    .map(|&pixel| pixel as u8),
            );
        }
        Ok(Self {
            pixels,
            width: right - left,
            height: bottom - top,
        })
    }

    fn contains(&self, x: f32, y: f32) -> bool {
        (0.0..1.0).contains(&x)
            && (0.0..1.0).contains(&y)
            && self.pixels
                [(y * self.height as f32) as usize * self.width + (x * self.width as f32) as usize]
                != 0
    }
}

fn dib(width: i32, height: i32) -> Result<(HBITMAP, *mut u32)> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = std::ptr::null_mut();
    let bitmap = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0)? };
    Ok((bitmap, pixels.cast()))
}

fn create_icon(side: i32, pixels: &[u32]) -> Result<HICON> {
    unsafe {
        let (color, raw) = dib(side, side)?;
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), raw, pixels.len());
        let side_px = side as usize;
        let mask_bits = vec![0u8; side_px.div_ceil(16) * 2 * side_px];
        let mask = CreateBitmap(side, side, 1, 1, Some(mask_bits.as_ptr().cast()));
        let result = CreateIconIndirect(&ICONINFO {
            fIcon: true.into(),
            hbmColor: color,
            hbmMask: mask,
            ..Default::default()
        });
        let _ = DeleteObject(mask.into());
        let _ = DeleteObject(color.into());
        result
    }
}

fn light_taskbar() -> bool {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast::<c_void>()),
            Some(&mut size),
        )
    };
    result == ERROR_SUCCESS && value != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_charge_and_percent_at_tray_sizes() {
        for side in [16, 20, 24, 32] {
            let headset = render(Glyph::Headphones, side, false).unwrap();
            assert!(headset[..side * side / 3].iter().any(|p| p >> 24 >= 128));
            assert!(headset[side * side * 2 / 3..]
                .iter()
                .any(|p| p >> 24 >= 128));
            for level in [4, 97, 100] {
                let glyph = Glyph::Charge(level);
                let pixels = render(glyph, side, false).unwrap();
                assert_eq!(pixels.len(), side * side);
                assert!(pixels[..side * side / 4].iter().any(|p| p >> 24 >= 128));
                assert!(pixels[side * side * 3 / 4..].iter().any(|p| p >> 24 >= 128));
                let light = render(glyph, side, true).unwrap();
                assert!(pixels
                    .iter()
                    .zip(light)
                    .all(|(dark, light)| (dark >> 24) == (light >> 24)));
            }
        }
    }
}
