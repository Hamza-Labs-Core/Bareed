//! Request encoded bytes only. Platform image conversion would decode before
//! the picture worker could inspect dimensions or apply allocation limits.
use super::{dimensions, read_image, ImageFormat, Result, BYTES};
use image::ImageEncoder;
use std::io::{self, Write};

#[derive(Default)]
struct Capped(Vec<u8>);
impl Write for Capped {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > BYTES - self.0.len() {
            return Err(io::Error::other("Encoded picture exceeds 8 MB."));
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn encode(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    dimensions(w, h)?;
    if rgba.len() != w as usize * h as usize * 4 {
        return Err("Incomplete clipboard picture.".into());
    }
    let mut out = Capped::default();
    image::codecs::png::PngEncoder::new(&mut out).write_image(
        rgba,
        w,
        h,
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(out.0)
}
fn normalize(data: &[u8]) -> Result<Vec<u8>> {
    let img = read_image(data, ImageFormat::Png)?.into_rgba8();
    encode(img.width(), img.height(), img.as_raw())
}

#[cfg(not(windows))]
pub(super) fn png() -> Result<Vec<u8>> {
    normalize(&read()?)
}

#[cfg(any(windows, test))]
const DIB_CAP: usize = super::PIXELS as usize * 4 + 124 + 4096;

fn valid_size(len: usize, cap: usize) -> bool {
    (1..=cap).contains(&len)
}

#[cfg(any(windows, test))]
fn first_supported(
    png: u32,
    mut read: impl FnMut(u32, usize) -> Option<Vec<u8>>,
) -> Result<Vec<u8>> {
    for id in [png, 17, 8] {
        // registered PNG, CF_DIBV5, CF_DIB
        if id == 0 {
            continue;
        }
        let Some(bytes) = read(id, if id == png { BYTES } else { DIB_CAP }) else {
            continue;
        };
        let result = if id == png {
            normalize(&bytes)
        } else {
            dib(&bytes)
        };
        if result.is_ok() {
            return result;
        }
    }
    Err("Copy a PNG or bitmap within the picture limits first.".into())
}

#[cfg(windows)]
pub(super) fn png() -> Result<Vec<u8>> {
    use windows_sys::Win32::System::{DataExchange::*, Memory::*};
    struct Open;
    impl Drop for Open {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
            }
        }
    }
    // Clipboard handles remain owned by Windows. Copy only while locked and open.
    let png = unsafe { RegisterClipboardFormatA(c"PNG".as_ptr().cast()) };
    first_supported(png, |id, cap| unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let _open = Open;
        if IsClipboardFormatAvailable(id) == 0 {
            return None;
        }
        let handle = GetClipboardData(id);
        if handle.is_null() {
            return None;
        }
        let len = GlobalSize(handle);
        if !valid_size(len, cap) {
            return None;
        }
        let ptr = GlobalLock(handle);
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), len).to_vec();
        GlobalUnlock(handle);
        Some(bytes)
    })
}

// Accept standard uncompressed BGR/BGRA DIBs only. Validate the stride and
// pixel span before allocating, including for top-down (negative height) DIBs.
#[cfg(any(windows, test))]
fn dib(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < 40 {
        return Err("Incomplete bitmap.".into());
    }
    let word = |i: usize| u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
    let header = word(0) as usize;
    let w = word(4);
    let height = word(8) as i32;
    let h = height.unsigned_abs();
    dimensions(w, h)?;
    let bits = word(12) >> 16;
    let masks = word(16) == 3;
    if !matches!(header, 40 | 108 | 124)
        || data.len() < header
        || word(12) & 65535 != 1
        || !matches!(bits, 24 | 32)
        || word(32) != 0
        || !(word(16) == 0
            || (masks
                && header >= 108
                && bits == 32
                && [word(40), word(44), word(48)] == [0xff0000, 0xff00, 0xff]))
    {
        return Err("Unsupported clipboard bitmap. Copy a PNG instead.".into());
    }
    let alpha = masks && word(52) == 0xff000000;
    let step = bits as usize / 8;
    let stride = (w as usize * step).next_multiple_of(4);
    let pixels = data
        .get(header..header + stride * h as usize)
        .ok_or("Incomplete bitmap.")?;
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h {
        let start = if height < 0 { y } else { h - 1 - y } as usize * stride;
        for px in pixels[start..start + w as usize * step].chunks_exact(step) {
            rgba.extend_from_slice(&[px[2], px[1], px[0], if alpha { px[3] } else { 255 }]);
        }
    }
    encode(w, h, &rgba)
}

#[cfg(any(unix, test))]
fn receive(rx: std::sync::mpsc::Receiver<Option<Vec<u8>>>) -> Result<Vec<u8>> {
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .map_err(|_| "Could not read the clipboard. Try copying the picture again.")?
        .ok_or_else(|| "Copy a PNG up to 8 MB first.".into())
}

#[cfg(target_os = "macos")]
fn read() -> Result<Vec<u8>> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG};
    use objc2_foundation::NSArray;
    let (tx, rx) = std::sync::mpsc::channel();
    slint::invoke_from_event_loop(move || {
        let board = NSPasteboard::generalPasteboard();
        let types = NSArray::from_slice(&[unsafe { NSPasteboardTypePNG }]);
        let bytes = board.availableTypeFromArray(&types).and_then(|ty| {
            let data = board.dataForType(&ty)?;
            valid_size(data.length(), BYTES).then(|| data.to_vec())
        });
        let _ = tx.send(bytes);
    })?;
    receive(rx)
}

#[cfg(any(target_os = "linux", test))]
fn require_loop(available: bool) -> Result<()> {
    if !available {
        return Err("Clipboard unavailable. Insert a picture from a file instead.".into());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn read() -> Result<Vec<u8>> {
    require_loop(crate::unix::GTK_RUNNING.load(std::sync::atomic::Ordering::Acquire))?;
    let (tx, rx) = std::sync::mpsc::channel();
    gtk::glib::idle_add_once(move || {
        if !gtk::is_initialized() {
            return;
        }
        let clipboard = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
        clipboard.request_contents(&gtk::gdk::Atom::intern("image/png"), move |_, data| {
            let _ = tx.send(usize::try_from(data.length()).is_ok_and(|n| valid_size(n, BYTES)).then(|| data.data()));
        });
    });
    receive(rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clipboard_availability_and_png_bounds() {
        assert!(require_loop(false).is_err());
        assert!(require_loop(true).is_ok());
        assert!(!valid_size(0, BYTES));
        assert!(valid_size(BYTES, BYTES));
        assert!(!valid_size(BYTES + 1, BYTES));
        let (tx, rx) = std::sync::mpsc::channel();
        drop(tx);
        assert!(receive(rx).unwrap_err().to_string().contains("clipboard"));
    }
    #[test]
    fn clipboard_limits_before_conversion_and_during_encoding() {
        let mut raw = [0u8; 44];
        raw[0] = 40;
        raw[4] = 1;
        raw[8] = 1;
        raw[12] = 1;
        raw[14] = 24;
        raw[40..43].copy_from_slice(&[1, 2, 3]);
        assert_eq!(
            read_image(&dib(&raw).unwrap(), ImageFormat::Png)
                .unwrap()
                .into_rgba8()
                .as_raw(),
            &[3, 2, 1, 255]
        );
        let mut tried = vec![];
        let fallback = first_supported(100, |id, cap| {
            tried.push(id);
            match id {
                17 => {
                    assert_eq!(cap, 48_000_000 + 124 + 4096);
                    Some(vec![0; 124])
                }
                8 => Some(raw.to_vec()),
                _ => None,
            }
        });
        assert_eq!(tried, [100, 17, 8]);
        assert_eq!(fallback.unwrap(), dib(&raw).unwrap());
        raw[4..8].copy_from_slice(&8193u32.to_le_bytes());
        assert!(dib(&raw).is_err());
        assert!(encode(4000, 3001, &[]).is_err());
        let mut out = Capped(vec![0; BYTES - 1]);
        assert!(out.write_all(&[1, 2]).is_err());
        assert_eq!(out.0.len(), BYTES - 1);
    }
}
