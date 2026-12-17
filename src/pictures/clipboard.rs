//! Request encoded bytes only. Platform image conversion would decode before
//! the picture worker could inspect dimensions or apply allocation limits.
use super::{dimensions, read_image, ImageFormat, Result, BYTES};
use image::ImageEncoder;
use std::io::{self, Write};

/// Outbound PNG encoding ceiling for Copy Image / Save Image As (valid compressed JPEGs
/// decoded up to 2560x2560 can legitimately exceed the 8 MiB inbound upload limit as lossless PNG).
const OUTPUT_PNG_BYTES: usize = 32 << 20;

struct Capped {
    buf: Vec<u8>,
    limit: usize,
}
impl Capped {
    fn new(limit: usize) -> Self {
        Self { buf: Vec::new(), limit }
    }
}
impl Write for Capped {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.limit.saturating_sub(self.buf.len()) {
            return Err(io::Error::other("Encoded picture exceeds limit."));
        }
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn encode_with_limit(w: u32, h: u32, rgba: &[u8], limit: usize) -> Result<Vec<u8>> {
    dimensions(w, h)?;
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or("Picture dimensions overflow.")?;
    if rgba.len() != expected {
        return Err("Incomplete clipboard picture.".into());
    }
    let mut out = Capped::new(limit);
    image::codecs::png::PngEncoder::new(&mut out).write_image(
        rgba,
        w,
        h,
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(out.buf)
}
pub(super) fn encode(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    encode_with_limit(w, h, rgba, BYTES)
}
pub(super) fn encode_output(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    encode_with_limit(w, h, rgba, OUTPUT_PNG_BYTES)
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

/// Build a standard bottom-up 32-bit BGRA `CF_DIB` payload (`BITMAPINFOHEADER` + pixels)
/// accepted by Windows Paint, Office, browsers, Slack, Discord, and Bareed's own `dib()` reader.
#[cfg(any(windows, test))]
fn build_dib_v5(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    dimensions(w, h)?;
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or("Picture dimensions overflow.")?;
    if rgba.len() != expected {
        return Err("Incomplete clipboard picture.".into());
    }
    let header_len = 124usize; // BITMAPV5HEADER (preserves alpha masks & readable as CF_DIBV5)
    let mut out = vec![0u8; header_len + expected];
    let put_u32 = |buf: &mut [u8], off: usize, v: u32| buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    put_u32(&mut out, 0, header_len as u32); // bV5Size
    put_u32(&mut out, 4, w); // bV5Width
    put_u32(&mut out, 8, h); // bV5Height (positive = bottom-up)
    out[12..14].copy_from_slice(&1u16.to_le_bytes()); // bV5Planes
    out[14..16].copy_from_slice(&32u16.to_le_bytes()); // bV5BitCount
    put_u32(&mut out, 16, 3); // BI_BITFIELDS
    put_u32(&mut out, 20, expected as u32); // bV5SizeImage
    put_u32(&mut out, 40, 0x00ff_0000); // bV5RedMask
    put_u32(&mut out, 44, 0x0000_ff00); // bV5GreenMask
    put_u32(&mut out, 48, 0x0000_00ff); // bV5BlueMask
    put_u32(&mut out, 52, 0xff00_0000); // bV5AlphaMask
    put_u32(&mut out, 56, 0x7352_4742); // LCS_sRGB ("sRGB")
    let row_bytes = w as usize * 4;
    for y in 0..h as usize {
        let src_row = &rgba[y * row_bytes..(y + 1) * row_bytes];
        let dst_off = header_len + (h as usize - 1 - y) * row_bytes;
        for (x, px) in src_row.chunks_exact(4).enumerate() {
            let p = dst_off + x * 4;
            out[p] = px[2]; // B
            out[p + 1] = px[1]; // G
            out[p + 2] = px[0]; // R
            out[p + 3] = px[3]; // A
        }
    }
    Ok(out)
}

/// Write an RGBA8 picture to the system clipboard (PNG + DIBV5 on Windows, PNG on macOS/Linux).
#[cfg(windows)]
pub(super) fn write_rgba(
    owner: windows_sys::Win32::Foundation::HWND,
    w: u32,
    h: u32,
    rgba: &[u8],
) -> Result<()> {
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        System::{DataExchange::*, Memory::*},
    };
    if owner.is_null() {
        return Err("Clipboard owner window unavailable.".into());
    }
    let png_bytes = encode_output(w, h, rgba)?;
    let dib_bytes = build_dib_v5(w, h, rgba)?;
    struct Open;
    impl Drop for Open {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
            }
        }
    }
    let set_bytes = |format_id: u32, data: &[u8]| -> bool {
        unsafe {
            let hmem = GlobalAlloc(GMEM_MOVEABLE, data.len());
            if hmem.is_null() {
                return false;
            }
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                GlobalFree(hmem);
                return false;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
            GlobalUnlock(hmem);
            if SetClipboardData(format_id, hmem).is_null() {
                GlobalFree(hmem);
                return false;
            }
            true
        }
    };
    let png_fmt = unsafe { RegisterClipboardFormatA(c"PNG".as_ptr().cast()) };
    unsafe {
        // Microsoft docs: passing NULL to OpenClipboard before EmptyClipboard leaves the
        // clipboard unowned and causes SetClipboardData to fail. Always pass a valid HWND.
        if OpenClipboard(owner) == 0 {
            return Err("Could not open the clipboard.".into());
        }
        let _open = Open;
        if EmptyClipboard() == 0 {
            return Err("Could not clear the clipboard.".into());
        }
        let mut ok = false;
        if png_fmt != 0 {
            ok |= set_bytes(png_fmt, &png_bytes);
        }
        // CF_DIBV5 = 17
        ok |= set_bytes(17, &dib_bytes);
        if !ok {
            return Err("Could not write the image to the clipboard.".into());
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn write_rgba(w: u32, h: u32, rgba: &[u8]) -> Result<()> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG};
    use objc2_foundation::NSData;
    let png_bytes = encode_output(w, h, rgba)?;
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    let data = NSData::with_bytes(&png_bytes);
    let ok = board.setData_forType(Some(&data), unsafe { NSPasteboardTypePNG });
    if !ok {
        return Err("Could not write the image to the clipboard.".into());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) fn write_rgba(w: u32, h: u32, rgba: &[u8]) -> Result<()> {
    require_loop(crate::unix::GTK_RUNNING.load(std::sync::atomic::Ordering::Acquire))?;
    let png_bytes = encode_output(w, h, rgba)?;
    let (tx, rx) = std::sync::mpsc::channel();
    gtk::glib::idle_add_once(move || {
        if !gtk::is_initialized() {
            let _ = tx.send(false);
            return;
        }
        let clipboard = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
        let targets = [gtk::TargetEntry::new("image/png", gtk::TargetFlags::empty(), 0)];
        let data = std::sync::Arc::new(png_bytes);
        let ok = clipboard.set_with_data(&targets, move |_, selection, _| {
            selection.set(&gtk::gdk::Atom::intern("image/png"), 8, &data);
        });
        let _ = tx.send(ok);
    });
    if rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap_or(false)
    {
        Ok(())
    } else {
        Err("Could not write the image to the clipboard.".into())
    }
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
        let mut out = Capped {
            buf: vec![0; BYTES - 1],
            limit: BYTES,
        };
        assert!(out.write_all(&[1, 2]).is_err());
        assert_eq!(out.buf.len(), BYTES - 1);
        // Outbound Copy/Save PNG limit allows >8 MiB valid decoded images up to OUTPUT_PNG_BYTES.
        let mut out_big = Capped {
            buf: vec![0; BYTES],
            limit: OUTPUT_PNG_BYTES,
        };
        assert!(out_big.write_all(&[1, 2, 3, 4]).is_ok());
        assert_eq!(out_big.buf.len(), BYTES + 4);
        #[cfg(windows)]
        assert!(write_rgba(std::ptr::null_mut(), 1, 1, &[0, 0, 0, 255]).is_err());

        // Verify build_dib_v5 round-trips cleanly through dib() with full alpha intact!
        let rgba = [
            10u8, 20, 30, 255, 200, 100, 50, 128,
            0, 255, 0, 64, 255, 0, 255, 255,
        ];
        let v5 = build_dib_v5(2, 2, &rgba).expect("build CF_DIBV5");
        let rt_png = dib(&v5).expect("decode CF_DIBV5 back to PNG");
        let rt_rgba = read_image(&rt_png, ImageFormat::Png)
            .unwrap()
            .into_rgba8();
        assert_eq!(rt_rgba.as_raw().as_slice(), &rgba);
    }
}
