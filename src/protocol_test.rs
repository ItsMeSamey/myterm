//! User-facing visual gallery and test-only assertions using the embedded VT.
#[cfg(test)]
use super::{MytermCell, MytermSnapshot, Shared, Size, ghostty, mutex};
#[cfg(test)]
use std::{ffi::c_void, sync::Arc};
use std::io::{self, Write};

// The gallery always displays the same four-color 2x2 PNG. Preserve the
// exact bytes produced by the pinned encoder without linking its encoder
// path into the normal executable. Real protocol tests still generate PNGs.
const GALLERY_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAF0lEQVR4nGMSfO75/z8Dw39GIP4PYgEASuAIPv5Xk4wAAAAASUVORK5CYII=";

#[cfg(test)]
fn b64(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as usize) << 16
            | (c.get(1).copied().unwrap_or(0) as usize) << 8
            | c.get(2).copied().unwrap_or(0) as usize;
        for (j, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            result.push(if j > c.len() {
                '='
            } else {
                TABLE[(n >> shift) & 63] as char
            });
        }
    }
    result
}
#[cfg(test)]
fn png_image() -> io::Result<Vec<u8>> {
    let mut png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png, 2, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header()?;
        writer.write_image_data(&[
            17, 231, 73, 255, 255, 0, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ])?;
    }
    Ok(png)
}
#[cfg(test)]
fn image(id: u32, png: &[u8], row: u32, col: u32) -> String {
    format!(
        "\x1b[{row};{col}H\x1b_Ga=T,f=100,i={id},c=4,r=2,C=1,q=2;{}\x1b\\",
        b64(png)
    )
}
#[cfg(test)]
fn snapshot(b: &mut ghostty::Backend) -> (MytermSnapshot, Vec<MytermCell>) {
    let mut m = MytermSnapshot::default();
    let n = unsafe { b.snapshot(std::ptr::null_mut(), 0, &mut m) };
    let mut v = vec![MytermCell::default(); n];
    unsafe {
        b.snapshot(v.as_mut_ptr(), v.len(), &mut m);
    }
    (m, v)
}
#[cfg(test)]
fn check(ok: bool, name: &str) -> Result<(), String> {
    if ok {
        println!("PASS {name}");
        Ok(())
    } else {
        Err(name.to_owned())
    }
}
#[cfg(test)]
fn feed(b: &mut ghostty::Backend, data: &[u8]) {
    // Exercise split controls and UTF-8 at every boundary, including APC payload.
    for byte in data {
        b.write(std::slice::from_ref(byte));
    }
}
#[cfg(test)]
#[derive(Default)]
struct Images {
    count: usize,
    exact: bool,
}
#[cfg(test)]
unsafe extern "C" fn capture(ctx: *mut c_void, img: *const ghostty::MytermImage) {
    let o = unsafe { &mut *ctx.cast::<Images>() };
    let i = unsafe { &*img };
    o.count += 1;
    if i.len == 16 && !i.pixels.is_null() && i.width == 2 && i.height == 2 {
        o.exact |= unsafe { std::slice::from_raw_parts(i.pixels, 16) }
            == [
                17, 231, 73, 255, 255, 0, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
            ];
    }
}
#[cfg(test)]
fn images(b: &mut ghostty::Backend) -> Images {
    let mut o = Images::default();
    for layer in 0..3 {
        b.visit_images(layer, capture, (&mut o as *mut Images).cast());
    }
    o
}
#[cfg(test)]
fn run() -> Result<(), String> {
    let size = Size::new(80, 25).unwrap();
    let shared = Arc::new(Shared::new(size).map_err(|e| e.to_string())?);
    let mut b = ghostty::Backend::new(size, 10000, shared.clone()).map_err(|e| e.to_string())?;
    let (_, v) = snapshot(&mut b);
    check(
        v.iter().all(|c| c.bg == 0 && c.fg == 0xffffff),
        "pure black and white defaults",
    )?;
    feed(&mut b, b"\x1b[31mR\x1b[38;2;1;2;3;48;2;4;5;6mT\x1b[0m");
    feed(&mut b, "漢e\u{301}".as_bytes());
    let (_, v) = snapshot(&mut b);
    check(
        v[0].ch == 82
            && v[0].fg == 0xcc6666
            && v[1].ch == 84
            && v[1].fg == 0x010203
            && v[1].bg == 0x040506,
        "ANSI/truecolor and background",
    )?;
    check(
        v[2].ch == 0x6f22
            && v[2].flags & 16 != 0
            && v[3].flags & 32 != 0
            && v[4].combining[0] == 0x301,
        "split UTF-8, wide and combining cells",
    )?;
    feed(
        &mut b,
        b"\x1b[4;10H\x1b[6n\x1b_Ga=q,t=d,f=24,s=1,v=1,i=123;AAAA\x1b\\",
    );
    let reply: Vec<_> = mutex(&shared.commands).input.drain(..).collect();
    let reply = String::from_utf8_lossy(&reply);
    check(
        reply.contains("\x1b[4;10R") && reply.contains("i=123;OK"),
        "exact DSR and Kitty query responses",
    )?;
    feed(
        &mut b,
        b"\x1b[?1049h\x1b[?2004h\x1b[?1004h\x1b[?1006h\x1b[?1003h\x1b[HALT",
    );
    let (m, v) = snapshot(&mut b);
    check(
        m.mode & (8 | 4 | 256 | 128 | 64) == (8 | 4 | 256 | 128 | 64) && v[0].ch == 65,
        "alternate screen, bracketed paste, focus and mouse modes",
    )?;
    feed(
        &mut b,
        b"\x1b[?1049l\x1b[?2004l\x1b[?1004l\x1b[?1006l\x1b[?1003l",
    );
    check(snapshot(&mut b).1[0].ch == 82, "primary screen restored")?;
    let png = png_image().map_err(|e| e.to_string())?;
    feed(&mut b, image(456, &png, 5, 8).as_bytes());
    let img = images(&mut b);
    check(
        img.count == 1 && img.exact,
        "chunked streamed PNG decoded to exact RGBA bytes",
    )?;
    feed(
        &mut b,
        b"\x1b[10;8H\x1b_Ga=T,t=d,f=32,s=1,v=1,i=457,c=1,r=1,C=1,q=2;mQAA/w==\x1b\\",
    );
    check(images(&mut b).count == 2, "multiple image placements")?;
    feed(
        &mut b,
        b"\x1b_Ga=d,d=I,i=456,q=2;\x1b\\\x1b_Ga=d,d=I,i=457,q=2;\x1b\\",
    );
    check(
        images(&mut b).count == 0 && b.memory().is_some_and(|m| m.image_bytes == 0),
        "image deletion frees storage",
    )?;
    feed(&mut b,b"\x1b]9;finished\x07\x1b]777;notify;Codex;Turn complete\x1b\\\x1b]99;;Kitty alert\x1b\\\x1b]9;4;1;50\x07\x07");
    let notices: Vec<_> = mutex(&shared.notices).pending.drain(..).collect();
    check(
        notices.len() == 4
            && notices[0].kind == 1
            && notices[0].body == "finished"
            && notices[1].title == "Codex"
            && notices[1].body == "Turn complete"
            && notices[2].title == "Kitty alert"
            && notices[3].kind == 2,
        "OSC 9, OSC 777, standalone OSC 99 and distinct BEL; progress silent",
    )?;
    // Bounded malformed/overlong control sequences. Avoid external reads, clipboard changes,
    // title changes, and arbitrary device commands in an interactive shell.
    for i in 0..1000 {
        let seq = match i % 6 {
            0 => b"\x1b[999999999999999999999;999999999999H".as_slice(),
            1 => b"\x1b_Ga=T,f=32,s=0,v=999999999,i=5,q=2;!!!\x1b\\",
            2 => b"\x1b[1;2;3;4;5;6;7;8;9;10;11;12;13;14;15;16;17;18;19;20m",
            3 => b"\x1bPinvalid\x1b\\",
            4 => b"\xf0\x80\xff\x1b[0m",
            _ => b"\x1b[?98765h\x1b[?98765l",
        };
        feed(&mut b, seq);
    }
    feed(&mut b, b"\x1b[0m\x1b[2J\x1b[HRECOVERY");
    check(
        snapshot(&mut b)
            .1
            .iter()
            .take(8)
            .map(|c| c.ch)
            .eq("RECOVERY".chars().map(u32::from)),
        "1000 malformed streams recover without crash or parser lock",
    )?;
    for i in 0..3000 {
        b.write(format!("line {i:04} abcdefghijklmnop\r\n").as_bytes());
    }
    b.scroll(Some(100));
    let (m, v) = snapshot(&mut b);
    check(
        m.display_offset == 100 && m.history_size >= 100 && v.iter().any(|c| c.ch == 108),
        "scrollback retained after stress",
    )?;
    b.scroll(None);
    b.resize(Size::new(132, 35).unwrap())
        .map_err(|e| e.to_string())?;
    let (m, v) = snapshot(&mut b);
    check(
        m.cols == 132 && m.rows == 35 && v.len() == 132 * 35,
        "resize/reflow after scrollback stress",
    )?;
    // Use the real Ghostty word selection across a soft-wrapped row.
    let small = Size::new(8, 4).unwrap();
    let shared2 = Arc::new(Shared::new(small).map_err(|e| e.to_string())?);
    let mut words = ghostty::Backend::new(small, 1000, shared2).map_err(|e| e.to_string())?;
    words.write(b"12345 abcdef");
    let (_, grid) = snapshot(&mut words);
    check(
        grid[7].flags & 256 != 0 && words.word_range(6) == Some((6, 11)),
        "word selection follows soft-wrapped text",
    )?;
    for _ in 0..30 {
        words.write(b"\r\nrow");
    }
    words.scroll(Some(10));
    let offset = snapshot(&mut words).0.display_offset;
    words.write(b"\x1b[>31u"); // Kitty extended keyboard reporting, including modifiers.
    let _ = words.key_input(1, 56, 2, 0, 0, b""); // Control key, no text input.
    check(
        offset > 0 && snapshot(&mut words).0.display_offset == offset,
        "modifier-only Kitty key events preserve scrolled viewport",
    )?;
    Ok(())
}
fn emit() -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "\x1b[0mMyTerm live protocol gallery")?;
    for i in 0..16 {
        write!(out, "\x1b[38;5;{i}m {i:02} ")?;
    }
    writeln!(
        out,
        "\x1b[0m\n\x1b[1mBold\x1b[0m \x1b[3mItalic\x1b[0m \x1b[4mUnderline\x1b[0m \x1b[9mStrike\x1b[0m \x1b[7mInverse\x1b[0m"
    )?;
    writeln!(out, "Unicode: 漢字 e\u{301} ┌─┐ → ≠ λ 👩‍💻")?;
    for i in (0..=255).step_by(8) {
        write!(out, "\x1b[48;2;{i};{};128m ", 255 - i)?;
    }
    writeln!(out, "\x1b[0m\nKitty streamed PNG (four colored quadrants):")?;
    write!(
        out,
        "\x1b_Ga=T,f=100,i=52991,c=12,r=4,q=2;{}\x1b\\\n",
        GALLERY_PNG_BASE64
    )?;
    writeln!(out, "\x1b[0mGallery complete.")?;
    out.flush()
}
#[test]
fn static_gallery_png_matches_pinned_encoder_and_pixels() {
    let bytes = png_image().expect("generate the original gallery PNG");
    assert_eq!(bytes.len(), 80);
    // Base64 is lossless here: this checks every original compressed byte.
    assert_eq!(b64(&bytes), GALLERY_PNG_BASE64);
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("decode the gallery PNG");
    let mut pixels = [0u8; 16];
    let info = reader.next_frame(&mut pixels).expect("decode gallery pixels");
    assert_eq!((info.width, info.height, info.bit_depth, info.color_type),
        (2, 2, png::BitDepth::Eight, png::ColorType::Rgba));
    assert_eq!(info.buffer_size(), pixels.len());
    assert_eq!(pixels, [17, 231, 73, 255, 255, 0, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255]);
}

#[test]
fn protocol_assertions() {
    run().unwrap_or_else(|error| panic!("Terminal protocol assertion failed: {error}"));
}

#[unsafe(no_mangle)]
pub extern "C" fn myterm_emit_gallery() -> i32 {
    match emit() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Cannot write terminal gallery: {e}");
            1
        }
    }
}
