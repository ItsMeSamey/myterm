use crate::ghostty_ffi::*;
use std::{ffi::c_void, io, sync::OnceLock};
const MAX: usize = 8 * 1024 * 1024;
unsafe extern "C" fn decode(
    _: *mut c_void,
    a: *const GhosttyAllocator,
    data: *const u8,
    len: usize,
    out: *mut GhosttySysImage,
) -> bool {
    std::panic::catch_unwind(|| {
        if data.is_null() || out.is_null() || len < 24 || len > MAX {
            return false;
        }
        let input = unsafe { std::slice::from_raw_parts(data, len) };
        if input.get(..8) != Some(b"\x89PNG\r\n\x1a\n") || input.get(12..16) != Some(b"IHDR") {
            return false;
        }
        let w = u32::from_be_bytes([input[16], input[17], input[18], input[19]]);
        let h = u32::from_be_bytes([input[20], input[21], input[22], input[23]]);
        let Some(n) = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return false;
        };
        if w == 0 || h == 0 || w > 8192 || h > 8192 || n > MAX {
            return false;
        }
        let mut dec =
            png::Decoder::new_with_limits(std::io::Cursor::new(input), png::Limits { bytes: MAX });
        dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        dec.set_ignore_text_chunk(true);
        let Ok(mut reader) = dec.read_info() else {
            return false;
        };
        if reader.info().width != w
            || reader.info().height != h
            || reader.info().animation_control.is_some()
        {
            return false;
        }
        let ptr = unsafe { ghostty_alloc(a, n) };
        if ptr.is_null() {
            return false;
        }
        struct Owned(*const GhosttyAllocator, *mut u8, usize);
        impl Drop for Owned {
            fn drop(&mut self) {
                unsafe { ghostty_free(self.0, self.1, self.2) }
            }
        }
        let owned = Owned(a, ptr, n);
        unsafe { std::ptr::write_bytes(ptr, 0, n) };
        let pixels = unsafe { std::slice::from_raw_parts_mut(ptr, n) };
        let Ok(info) = reader.next_frame(pixels) else {
            return false;
        };
        if info.width != w || info.height != h || info.bit_depth != png::BitDepth::Eight {
            return false;
        }
        let channels = match info.color_type {
            png::ColorType::Rgba => 4,
            png::ColorType::Rgb => 3,
            png::ColorType::GrayscaleAlpha => 2,
            png::ColorType::Grayscale => 1,
            _ => return false,
        };
        if info.buffer_size() != n / 4 * channels {
            return false;
        }
        if channels != 4 {
            for i in (0..n / 4).rev() {
                let j = i * channels;
                let v = match channels {
                    3 => [pixels[j], pixels[j + 1], pixels[j + 2], 255],
                    2 => [pixels[j], pixels[j], pixels[j], pixels[j + 1]],
                    _ => [pixels[j], pixels[j], pixels[j], 255],
                };
                pixels[i * 4..i * 4 + 4].copy_from_slice(&v);
            }
        }
        unsafe {
            out.write(GhosttySysImage {
                width: w,
                height: h,
                data: ptr,
                data_len: n,
            })
        };
        std::mem::forget(owned);
        true
    })
    .unwrap_or(false)
}
pub fn install() -> io::Result<()> {
    static INSTALL: OnceLock<GhosttyResult> = OnceLock::new();
    let rc = *INSTALL.get_or_init(|| unsafe {
        ghostty_sys_set(
            GHOSTTY_SYS_OPT_DECODE_PNG,
            decode as *const () as *const c_void,
        )
    });
    if rc == GHOSTTY_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Ghostty PNG install failed: {rc}"
        )))
    }
}
