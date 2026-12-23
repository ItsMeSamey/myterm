//! Native keyboard normalization and Ghostty key protocol synthesis.
//! The Qt adapter extracts raw Qt key/scancode/modifier facts and a borrowed
//! UTF-16 string. No Qt object or foreign buffer is retained. Ordinary keys
//! use only stack values, including synthesized control/meta text.
use crate::ghostty_ffi::*;
use std::mem::size_of;

pub const KEYPAD: u32 = 1;
pub const GROUP_SWITCH: u32 = 2;
pub const EVDEV_SCAN: u32 = 4;
pub const RELEASE: u32 = 8;

pub const TEXT_NONE: u8 = 0;
pub const TEXT_ORIGINAL: u8 = 1;
pub const TEXT_SYNTHESIZED: u8 = 2;

const SHIFT: u16 = 1;
const CTRL: u16 = 2;
const ALT: u16 = 4;
const META: u16 = 8;
const CAPS: u16 = 16;
const NUM: u16 = 32;

// Stable Qt::Key numeric values, independent of Qt's native event types.
const QT_ESCAPE: u32 = 0x0100_0000;
const QT_TAB: u32 = 0x0100_0001;
const QT_BACKTAB: u32 = 0x0100_0002;
const QT_BACKSPACE: u32 = 0x0100_0003;
const QT_RETURN: u32 = 0x0100_0004;
const QT_ENTER: u32 = 0x0100_0005;
const QT_INSERT: u32 = 0x0100_0006;
const QT_DELETE: u32 = 0x0100_0007;
const QT_PAUSE: u32 = 0x0100_0008;
const QT_PRINT: u32 = 0x0100_0009;
const QT_HOME: u32 = 0x0100_0010;
const QT_END: u32 = 0x0100_0011;
const QT_LEFT: u32 = 0x0100_0012;
const QT_UP: u32 = 0x0100_0013;
const QT_RIGHT: u32 = 0x0100_0014;
const QT_DOWN: u32 = 0x0100_0015;
const QT_PAGE_UP: u32 = 0x0100_0016;
const QT_PAGE_DOWN: u32 = 0x0100_0017;
const QT_SHIFT: u32 = 0x0100_0020;
const QT_CTRL: u32 = 0x0100_0021;
const QT_META: u32 = 0x0100_0022;
const QT_ALT: u32 = 0x0100_0023;
const QT_CAPS: u32 = 0x0100_0024;
const QT_NUM: u32 = 0x0100_0025;
const QT_SCROLL: u32 = 0x0100_0026;
const QT_F1: u32 = 0x0100_0030;
const QT_F25: u32 = 0x0100_0048;
const QT_MENU: u32 = 0x0100_0055;
const QT_ALTGR: u32 = 0x0100_1103;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MytermNativeKeyInput {
    pub qt_key: u32,
    pub native_scan: u32,
    // A single lowercased Unicode scalar from Qt, only for non-ASCII keys.
    // Qt owns the host Unicode case mapping; Rust decides whether to use it.
    pub unicode_lower: u32,
    pub modifiers: u16,
    pub right_mods: u16,
    pub flags: u32,
    pub exited: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MytermNativeKeyPlan {
    pub logical: u32,
    pub key: u32,
    pub base: u32,
    pub policy: u32,
    pub mods: u16,
    pub consumed: u16,
    pub text_kind: u8,
    pub text_len: u8,
    pub text_bytes: [u8; 4],
    pub reserved: [u8; 2],
}

const _: () = assert!(size_of::<MytermNativeKeyInput>() == 24);
const _: () = assert!(size_of::<MytermNativeKeyPlan>() == 28);

// Linux evdev codes are a stable UAPI (linux/input-event-codes.h). Qt's
// Wayland and XCB platform plugins report the XKB keycode (evdev + 8).
fn evdev_key(scan: u32) -> u32 {
    match scan {
        1 => GHOSTTY_KEY_ESCAPE,           // KEY_ESC
        2 => GHOSTTY_KEY_DIGIT_1,          // KEY_1
        3 => GHOSTTY_KEY_DIGIT_2,          // KEY_2
        4 => GHOSTTY_KEY_DIGIT_3,          // KEY_3
        5 => GHOSTTY_KEY_DIGIT_4,          // KEY_4
        6 => GHOSTTY_KEY_DIGIT_5,          // KEY_5
        7 => GHOSTTY_KEY_DIGIT_6,          // KEY_6
        8 => GHOSTTY_KEY_DIGIT_7,          // KEY_7
        9 => GHOSTTY_KEY_DIGIT_8,          // KEY_8
        10 => GHOSTTY_KEY_DIGIT_9,         // KEY_9
        11 => GHOSTTY_KEY_DIGIT_0,         // KEY_0
        12 => GHOSTTY_KEY_MINUS,           // KEY_MINUS
        13 => GHOSTTY_KEY_EQUAL,           // KEY_EQUAL
        14 => GHOSTTY_KEY_BACKSPACE,       // KEY_BACKSPACE
        15 => GHOSTTY_KEY_TAB,             // KEY_TAB
        16 => GHOSTTY_KEY_Q,               // KEY_Q
        17 => GHOSTTY_KEY_W,               // KEY_W
        18 => GHOSTTY_KEY_E,               // KEY_E
        19 => GHOSTTY_KEY_R,               // KEY_R
        20 => GHOSTTY_KEY_T,               // KEY_T
        21 => GHOSTTY_KEY_Y,               // KEY_Y
        22 => GHOSTTY_KEY_U,               // KEY_U
        23 => GHOSTTY_KEY_I,               // KEY_I
        24 => GHOSTTY_KEY_O,               // KEY_O
        25 => GHOSTTY_KEY_P,               // KEY_P
        26 => GHOSTTY_KEY_BRACKET_LEFT,    // KEY_LEFTBRACE
        27 => GHOSTTY_KEY_BRACKET_RIGHT,   // KEY_RIGHTBRACE
        28 => GHOSTTY_KEY_ENTER,           // KEY_ENTER
        29 => GHOSTTY_KEY_CONTROL_LEFT,    // KEY_LEFTCTRL
        30 => GHOSTTY_KEY_A,               // KEY_A
        31 => GHOSTTY_KEY_S,               // KEY_S
        32 => GHOSTTY_KEY_D,               // KEY_D
        33 => GHOSTTY_KEY_F,               // KEY_F
        34 => GHOSTTY_KEY_G,               // KEY_G
        35 => GHOSTTY_KEY_H,               // KEY_H
        36 => GHOSTTY_KEY_J,               // KEY_J
        37 => GHOSTTY_KEY_K,               // KEY_K
        38 => GHOSTTY_KEY_L,               // KEY_L
        39 => GHOSTTY_KEY_SEMICOLON,       // KEY_SEMICOLON
        40 => GHOSTTY_KEY_QUOTE,           // KEY_APOSTROPHE
        41 => GHOSTTY_KEY_BACKQUOTE,       // KEY_GRAVE
        42 => GHOSTTY_KEY_SHIFT_LEFT,      // KEY_LEFTSHIFT
        43 => GHOSTTY_KEY_BACKSLASH,       // KEY_BACKSLASH
        44 => GHOSTTY_KEY_Z,               // KEY_Z
        45 => GHOSTTY_KEY_X,               // KEY_X
        46 => GHOSTTY_KEY_C,               // KEY_C
        47 => GHOSTTY_KEY_V,               // KEY_V
        48 => GHOSTTY_KEY_B,               // KEY_B
        49 => GHOSTTY_KEY_N,               // KEY_N
        50 => GHOSTTY_KEY_M,               // KEY_M
        51 => GHOSTTY_KEY_COMMA,           // KEY_COMMA
        52 => GHOSTTY_KEY_PERIOD,          // KEY_DOT
        53 => GHOSTTY_KEY_SLASH,           // KEY_SLASH
        54 => GHOSTTY_KEY_SHIFT_RIGHT,     // KEY_RIGHTSHIFT
        55 => GHOSTTY_KEY_NUMPAD_MULTIPLY, // KEY_KPASTERISK
        56 => GHOSTTY_KEY_ALT_LEFT,        // KEY_LEFTALT
        57 => GHOSTTY_KEY_SPACE,           // KEY_SPACE
        58 => GHOSTTY_KEY_CAPS_LOCK,       // KEY_CAPSLOCK
        59 => GHOSTTY_KEY_F1,              // KEY_F1
        60 => GHOSTTY_KEY_F2,              // KEY_F2
        61 => GHOSTTY_KEY_F3,              // KEY_F3
        62 => GHOSTTY_KEY_F4,              // KEY_F4
        63 => GHOSTTY_KEY_F5,              // KEY_F5
        64 => GHOSTTY_KEY_F6,              // KEY_F6
        65 => GHOSTTY_KEY_F7,              // KEY_F7
        66 => GHOSTTY_KEY_F8,              // KEY_F8
        67 => GHOSTTY_KEY_F9,              // KEY_F9
        68 => GHOSTTY_KEY_F10,             // KEY_F10
        69 => GHOSTTY_KEY_NUM_LOCK,        // KEY_NUMLOCK
        70 => GHOSTTY_KEY_SCROLL_LOCK,     // KEY_SCROLLLOCK
        71 => GHOSTTY_KEY_NUMPAD_7,        // KEY_KP7
        72 => GHOSTTY_KEY_NUMPAD_8,        // KEY_KP8
        73 => GHOSTTY_KEY_NUMPAD_9,        // KEY_KP9
        74 => GHOSTTY_KEY_NUMPAD_SUBTRACT, // KEY_KPMINUS
        75 => GHOSTTY_KEY_NUMPAD_4,        // KEY_KP4
        76 => GHOSTTY_KEY_NUMPAD_5,        // KEY_KP5
        77 => GHOSTTY_KEY_NUMPAD_6,        // KEY_KP6
        78 => GHOSTTY_KEY_NUMPAD_ADD,      // KEY_KPPLUS
        79 => GHOSTTY_KEY_NUMPAD_1,        // KEY_KP1
        80 => GHOSTTY_KEY_NUMPAD_2,        // KEY_KP2
        81 => GHOSTTY_KEY_NUMPAD_3,        // KEY_KP3
        82 => GHOSTTY_KEY_NUMPAD_0,        // KEY_KP0
        83 => GHOSTTY_KEY_NUMPAD_DECIMAL,  // KEY_KPDOT
        86 => GHOSTTY_KEY_INTL_BACKSLASH,  // KEY_102ND
        87 => GHOSTTY_KEY_F11,             // KEY_F11
        88 => GHOSTTY_KEY_F12,             // KEY_F12
        96 => GHOSTTY_KEY_NUMPAD_ENTER,    // KEY_KPENTER
        97 => GHOSTTY_KEY_CONTROL_RIGHT,   // KEY_RIGHTCTRL
        98 => GHOSTTY_KEY_NUMPAD_DIVIDE,   // KEY_KPSLASH
        99 => GHOSTTY_KEY_PRINT_SCREEN,    // KEY_SYSRQ
        100 => GHOSTTY_KEY_ALT_RIGHT,      // KEY_RIGHTALT
        102 => GHOSTTY_KEY_HOME,           // KEY_HOME
        103 => GHOSTTY_KEY_ARROW_UP,       // KEY_UP
        104 => GHOSTTY_KEY_PAGE_UP,        // KEY_PAGEUP
        105 => GHOSTTY_KEY_ARROW_LEFT,     // KEY_LEFT
        106 => GHOSTTY_KEY_ARROW_RIGHT,    // KEY_RIGHT
        107 => GHOSTTY_KEY_END,            // KEY_END
        108 => GHOSTTY_KEY_ARROW_DOWN,     // KEY_DOWN
        109 => GHOSTTY_KEY_PAGE_DOWN,      // KEY_PAGEDOWN
        110 => GHOSTTY_KEY_INSERT,         // KEY_INSERT
        111 => GHOSTTY_KEY_DELETE,         // KEY_DELETE
        117 => GHOSTTY_KEY_NUMPAD_EQUAL,   // KEY_KPEQUAL
        119 => GHOSTTY_KEY_PAUSE,          // KEY_PAUSE
        121 => GHOSTTY_KEY_NUMPAD_COMMA,   // KEY_KPCOMMA
        125 => GHOSTTY_KEY_META_LEFT,      // KEY_LEFTMETA
        126 => GHOSTTY_KEY_META_RIGHT,     // KEY_RIGHTMETA
        127 => GHOSTTY_KEY_CONTEXT_MENU,   // KEY_COMPOSE
        183 => GHOSTTY_KEY_F13,            // KEY_F13
        184 => GHOSTTY_KEY_F14,            // KEY_F14
        185 => GHOSTTY_KEY_F15,            // KEY_F15
        186 => GHOSTTY_KEY_F16,            // KEY_F16
        187 => GHOSTTY_KEY_F17,            // KEY_F17
        188 => GHOSTTY_KEY_F18,            // KEY_F18
        189 => GHOSTTY_KEY_F19,            // KEY_F19
        190 => GHOSTTY_KEY_F20,            // KEY_F20
        191 => GHOSTTY_KEY_F21,            // KEY_F21
        192 => GHOSTTY_KEY_F22,            // KEY_F22
        193 => GHOSTTY_KEY_F23,            // KEY_F23
        194 => GHOSTTY_KEY_F24,            // KEY_F24
        _ => GHOSTTY_KEY_UNIDENTIFIED,
    }
}

fn logical_key(k: u32, keypad: bool) -> u32 {
    if (b'A' as u32..=b'Z' as u32).contains(&k) {
        return GHOSTTY_KEY_A + k - b'A' as u32;
    }
    if (b'0' as u32..=b'9' as u32).contains(&k) {
        let start = if keypad {
            GHOSTTY_KEY_NUMPAD_0
        } else {
            GHOSTTY_KEY_DIGIT_0
        };
        return start + k - b'0' as u32;
    }
    if (QT_F1..=QT_F25).contains(&k) {
        return GHOSTTY_KEY_F1 + k - QT_F1;
    }
    let kp = |normal, numpad| if keypad { numpad } else { normal };
    match k {
        QT_ESCAPE => GHOSTTY_KEY_ESCAPE,
        QT_BACKSPACE => GHOSTTY_KEY_BACKSPACE,
        QT_RETURN => GHOSTTY_KEY_ENTER,
        QT_ENTER => GHOSTTY_KEY_NUMPAD_ENTER,
        QT_TAB | QT_BACKTAB => GHOSTTY_KEY_TAB,
        QT_INSERT => kp(GHOSTTY_KEY_INSERT, GHOSTTY_KEY_NUMPAD_INSERT),
        QT_DELETE => kp(GHOSTTY_KEY_DELETE, GHOSTTY_KEY_NUMPAD_DELETE),
        QT_HOME => kp(GHOSTTY_KEY_HOME, GHOSTTY_KEY_NUMPAD_HOME),
        QT_END => kp(GHOSTTY_KEY_END, GHOSTTY_KEY_NUMPAD_END),
        QT_PAGE_UP => kp(GHOSTTY_KEY_PAGE_UP, GHOSTTY_KEY_NUMPAD_PAGE_UP),
        QT_PAGE_DOWN => kp(GHOSTTY_KEY_PAGE_DOWN, GHOSTTY_KEY_NUMPAD_PAGE_DOWN),
        QT_LEFT => kp(GHOSTTY_KEY_ARROW_LEFT, GHOSTTY_KEY_NUMPAD_LEFT),
        QT_RIGHT => kp(GHOSTTY_KEY_ARROW_RIGHT, GHOSTTY_KEY_NUMPAD_RIGHT),
        QT_UP => kp(GHOSTTY_KEY_ARROW_UP, GHOSTTY_KEY_NUMPAD_UP),
        QT_DOWN => kp(GHOSTTY_KEY_ARROW_DOWN, GHOSTTY_KEY_NUMPAD_DOWN),
        0x20 => GHOSTTY_KEY_SPACE,
        QT_SHIFT => GHOSTTY_KEY_SHIFT_LEFT,
        QT_CTRL => GHOSTTY_KEY_CONTROL_LEFT,
        QT_ALT => GHOSTTY_KEY_ALT_LEFT,
        QT_ALTGR => GHOSTTY_KEY_ALT_RIGHT,
        QT_META => GHOSTTY_KEY_META_LEFT,
        QT_CAPS => GHOSTTY_KEY_CAPS_LOCK,
        QT_NUM => GHOSTTY_KEY_NUM_LOCK,
        QT_SCROLL => GHOSTTY_KEY_SCROLL_LOCK,
        QT_MENU => GHOSTTY_KEY_CONTEXT_MENU,
        QT_PAUSE => GHOSTTY_KEY_PAUSE,
        QT_PRINT => GHOSTTY_KEY_PRINT_SCREEN,
        0x21 => GHOSTTY_KEY_DIGIT_1, // !
        0x40 => GHOSTTY_KEY_DIGIT_2, // @
        0x23 => GHOSTTY_KEY_DIGIT_3, // #
        0x24 => GHOSTTY_KEY_DIGIT_4, // $
        0x25 => GHOSTTY_KEY_DIGIT_5, // %
        0x5e => GHOSTTY_KEY_DIGIT_6, // ^
        0x26 => GHOSTTY_KEY_DIGIT_7, // &
        0x2a => kp(GHOSTTY_KEY_DIGIT_8, GHOSTTY_KEY_NUMPAD_MULTIPLY), // *
        0x28 => GHOSTTY_KEY_DIGIT_9, // (
        0x29 => GHOSTTY_KEY_DIGIT_0, // )
        0x2d | 0x5f => kp(GHOSTTY_KEY_MINUS, GHOSTTY_KEY_NUMPAD_SUBTRACT),
        0x3d | 0x2b => kp(GHOSTTY_KEY_EQUAL, GHOSTTY_KEY_NUMPAD_ADD),
        0x5b | 0x7b => GHOSTTY_KEY_BRACKET_LEFT,
        0x5d | 0x7d => GHOSTTY_KEY_BRACKET_RIGHT,
        0x5c | 0x7c => GHOSTTY_KEY_BACKSLASH,
        0x3b | 0x3a => GHOSTTY_KEY_SEMICOLON,
        0x27 | 0x22 => GHOSTTY_KEY_QUOTE,
        0x60 | 0x7e => GHOSTTY_KEY_BACKQUOTE,
        0x2c | 0x3c => GHOSTTY_KEY_COMMA,
        0x2e | 0x3e => kp(GHOSTTY_KEY_PERIOD, GHOSTTY_KEY_NUMPAD_DECIMAL),
        0x2f | 0x3f => kp(GHOSTTY_KEY_SLASH, GHOSTTY_KEY_NUMPAD_DIVIDE),
        _ => GHOSTTY_KEY_UNIDENTIFIED,
    }
}

fn base_ascii(key: u32) -> u32 {
    match key {
        GHOSTTY_KEY_A..=GHOSTTY_KEY_Z => b'a' as u32 + key - GHOSTTY_KEY_A,
        GHOSTTY_KEY_DIGIT_0..=GHOSTTY_KEY_DIGIT_9 => b'0' as u32 + key - GHOSTTY_KEY_DIGIT_0,
        GHOSTTY_KEY_NUMPAD_0..=GHOSTTY_KEY_NUMPAD_9 => b'0' as u32 + key - GHOSTTY_KEY_NUMPAD_0,
        GHOSTTY_KEY_SPACE => b' ' as u32,
        GHOSTTY_KEY_BACKQUOTE => b'`' as u32,
        GHOSTTY_KEY_BACKSLASH => b'\\' as u32,
        GHOSTTY_KEY_BRACKET_LEFT => b'[' as u32,
        GHOSTTY_KEY_BRACKET_RIGHT => b']' as u32,
        GHOSTTY_KEY_COMMA => b',' as u32,
        GHOSTTY_KEY_EQUAL => b'=' as u32,
        GHOSTTY_KEY_MINUS => b'-' as u32,
        GHOSTTY_KEY_PERIOD => b'.' as u32,
        GHOSTTY_KEY_QUOTE => b'\'' as u32,
        GHOSTTY_KEY_SEMICOLON => b';' as u32,
        GHOSTTY_KEY_SLASH => b'/' as u32,
        _ => 0,
    }
}

fn own_modifier(key: u32) -> u16 {
    match key {
        GHOSTTY_KEY_SHIFT_LEFT | GHOSTTY_KEY_SHIFT_RIGHT => SHIFT,
        GHOSTTY_KEY_CONTROL_LEFT | GHOSTTY_KEY_CONTROL_RIGHT => CTRL,
        GHOSTTY_KEY_ALT_LEFT | GHOSTTY_KEY_ALT_RIGHT => ALT,
        GHOSTTY_KEY_META_LEFT | GHOSTTY_KEY_META_RIGHT => META,
        _ => 0,
    }
}

// Only the single-scalar case matters for caps and consumed modifiers.
// Match QString::toUcs4's replacement of a lone invalid UTF-16 surrogate;
// a multi-scalar commit remains original Qt text, not a synthesized key.
fn single_scalar(text: &[u16]) -> Option<u32> {
    let mut chars = char::decode_utf16(text.iter().copied());
    let first = chars.next()?.unwrap_or(char::REPLACEMENT_CHARACTER);
    chars.next().is_none().then_some(first as u32)
}

fn key_plan(input: MytermNativeKeyInput, text: &[u16]) -> MytermNativeKeyPlan {
    let k = input.qt_key;
    let keypad = input.flags & KEYPAD != 0;
    let release = input.flags & RELEASE != 0;
    let logical = logical_key(k, keypad);
    let policy_mods = input.modifiers & 15;
    let scalar = if k <= 0x10ffff { k } else { 0 };
    let policy = if release {
        0
    } else {
        crate::pane_ui::myterm_pane_key_policy(
            logical,
            u32::from(policy_mods),
            scalar,
            u32::from(k == QT_BACKTAB),
            input.exited,
        )
    };
    let mut result = MytermNativeKeyPlan {
        logical,
        policy,
        mods: policy_mods,
        ..Default::default()
    };
    if input.flags & EVDEV_SCAN != 0 && input.native_scan >= 8 {
        result.key = evdev_key(input.native_scan - 8);
    }
    if result.key == 0
        || keypad && (GHOSTTY_KEY_NUMPAD_UP..=GHOSTTY_KEY_NUMPAD_PAGE_DOWN).contains(&logical)
    {
        result.key = logical;
    }
    if k == QT_BACKTAB {
        result.mods |= SHIFT;
    }
    if keypad && (b'0' as u32..=b'9' as u32).contains(&k) {
        result.mods |= NUM;
    }
    let own = own_modifier(result.key);
    if release {
        result.mods &= !own;
    } else {
        result.mods |= own;
    }
    for (modifier, right, key) in [
        (SHIFT, 1 << 6, GHOSTTY_KEY_SHIFT_RIGHT),
        (CTRL, 1 << 7, GHOSTTY_KEY_CONTROL_RIGHT),
        (ALT, 1 << 8, GHOSTTY_KEY_ALT_RIGHT),
        (META, 1 << 9, GHOSTTY_KEY_META_RIGHT),
    ] {
        if result.mods & modifier != 0 && (input.right_mods & right != 0 || result.key == key) {
            result.mods |= right;
        }
    }
    result.base = if (b'A' as u32..=b'Z' as u32).contains(&k) {
        k + 32
    } else if logical != 0 && logical == result.key {
        base_ascii(logical)
    } else if (0x20..=0x10ffff).contains(&k) && k != 0x7f {
        if k < 0x80 { k } else { input.unicode_lower }
    } else {
        0
    };
    if release {
        return result;
    }
    // Qt text containing an ASCII control is not protocol text. Do not
    // rewrite the original event: legacy fallback still sees that text.
    let mut scalar = None;
    if !text.is_empty() && !text.iter().any(|&c| c < 32 || c == 127) {
        result.text_kind = TEXT_ORIGINAL;
        scalar = single_scalar(text);
    } else if result.base != 0 && result.mods & (CTRL | META) != 0 {
        let mut cp = result.base;
        if result.mods & SHIFT != 0 && (b'a' as u32..=b'z' as u32).contains(&cp) {
            cp -= 32;
        }
        if let Some(ch) = char::from_u32(cp) {
            result.text_len = ch.encode_utf8(&mut result.text_bytes).len() as u8;
            result.text_kind = TEXT_SYNTHESIZED;
            scalar = Some(cp);
        }
    }
    if let Some(cp) = scalar {
        if (b'a' as u32..=b'z' as u32).contains(&result.base) {
            let upper = (b'A' as u32..=b'Z' as u32).contains(&cp);
            if upper != (result.mods & SHIFT != 0) {
                result.mods |= CAPS;
            }
        }
        if result.mods & SHIFT != 0 && result.base != 0 && cp != result.base {
            result.consumed |= SHIFT;
        }
    }
    if input.flags & GROUP_SWITCH != 0 && result.text_kind != TEXT_NONE {
        result.consumed |= result.mods & (CTRL | ALT);
    }
    result
}

#[unsafe(no_mangle)]
pub extern "C" fn myterm_native_logical_key(qt_key: u32, keypad: u8) -> u32 {
    logical_key(qt_key, keypad != 0)
}

/// Borrow a QString's UTF-16 storage for this call only. The returned plan
/// contains no external pointer and synthesized UTF-8 fits its inline field.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_native_key_plan(
    input: *const MytermNativeKeyInput,
    text: *const u16,
    len: usize,
    out: *mut MytermNativeKeyPlan,
) -> i32 {
    let (Some(input), Some(out)) = (unsafe { input.as_ref() }, unsafe { out.as_mut() }) else {
        return 0;
    };
    if len > isize::MAX as usize / size_of::<u16>() || (len != 0 && text.is_null()) {
        return 0;
    }
    let text = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(text, len) }
    };
    *out = key_plan(*input, text);
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(
        k: u32,
        scan: u32,
        mods: u16,
        down: u16,
        flags: u32,
        text: &str,
    ) -> MytermNativeKeyPlan {
        let text: Vec<u16> = text.encode_utf16().collect();
        key_plan(
            MytermNativeKeyInput {
                qt_key: k,
                native_scan: scan,
                modifiers: mods,
                right_mods: down,
                flags,
                unicode_lower: char::from_u32(k)
                    .and_then(|c| {
                        let mut lower = c.to_lowercase();
                        let cp = lower.next()?;
                        lower.next().is_none().then_some(cp as u32)
                    })
                    .unwrap_or(0),
                ..Default::default()
            },
            &text,
        )
    }

    #[test]
    fn physical_layout_and_keypad_preserve_logical_policy() {
        // French AZERTY: physical US A, Qt logical Q. Policy follows Q;
        // Ghostty physical protocol follows A, and base remains Qt 'q'.
        let azerty = plan(b'Q' as u32, 30 + 8, 0, 0, EVDEV_SCAN, "q");
        assert_eq!(
            (azerty.logical, azerty.key, azerty.base),
            (GHOSTTY_KEY_Q, GHOSTTY_KEY_A, b'q' as u32)
        );
        let no_native = plan(b'Q' as u32, 30 + 8, 0, 0, 0, "q");
        assert_eq!(no_native.key, GHOSTTY_KEY_Q);
        assert_eq!(
            plan(QT_LEFT, 75 + 8, 0, 0, EVDEV_SCAN | KEYPAD, "").key,
            GHOSTTY_KEY_NUMPAD_LEFT
        );
        let num = plan(b'4' as u32, 75 + 8, 0, 0, EVDEV_SCAN | KEYPAD, "4");
        assert_eq!(
            (num.logical, num.key, num.base, num.mods),
            (GHOSTTY_KEY_NUMPAD_4, GHOSTTY_KEY_NUMPAD_4, b'4' as u32, NUM)
        );
        assert_eq!(
            plan(QT_BACKTAB, 15 + 8, CTRL, 0, EVDEV_SCAN, "").mods,
            SHIFT | CTRL
        );
    }

    #[test]
    fn right_modifiers_altgr_caps_and_selection_shortcuts() {
        let right_shift = plan(QT_SHIFT, 54 + 8, 0, 0, EVDEV_SCAN, "");
        assert_eq!(
            (right_shift.key, right_shift.mods),
            (GHOSTTY_KEY_SHIFT_RIGHT, SHIFT | (1 << 6))
        );
        let release = plan(QT_SHIFT, 54 + 8, SHIFT, 1 << 6, EVDEV_SCAN | RELEASE, "X");
        assert_eq!((release.mods, release.text_kind), (0, TEXT_NONE));
        let right_ctrl = plan(QT_CTRL, 97 + 8, 0, 0, EVDEV_SCAN, "");
        assert_eq!(
            (right_ctrl.key, right_ctrl.mods),
            (GHOSTTY_KEY_CONTROL_RIGHT, CTRL | (1 << 7))
        );
        // Modifier-only presses still go to the terminal protocol and do
        // not clear a local selection; Ctrl+Shift+C/V stay UI copy/paste.
        assert_eq!(right_ctrl.policy, crate::pane_ui::KEY_PROTOCOL);
        assert_ne!(
            crate::pane_ui::myterm_pane_modifier_only(right_ctrl.logical),
            0
        );
        assert_ne!(
            crate::pane_ui::myterm_pane_modifier_only(right_shift.logical),
            0
        );
        assert_eq!(
            plan(
                b'C' as u32,
                46 + 8,
                CTRL | SHIFT,
                1 << 7,
                EVDEV_SCAN,
                "\u{3}"
            )
            .policy,
            crate::pane_ui::KEY_COPY
        );
        assert_eq!(
            plan(
                b'V' as u32,
                47 + 8,
                CTRL | SHIFT,
                1 << 7,
                EVDEV_SCAN,
                "\u{16}"
            )
            .policy,
            crate::pane_ui::KEY_PASTE
        );
        let altgr = plan(
            b'Q' as u32,
            16 + 8,
            CTRL | ALT,
            1 << 8,
            EVDEV_SCAN | GROUP_SWITCH,
            "@",
        );
        assert_eq!(altgr.mods, CTRL | ALT | (1 << 8));
        assert_eq!(altgr.consumed, CTRL | ALT);
        assert_eq!(altgr.text_kind, TEXT_ORIGINAL);
        let caps = plan(b'A' as u32, 30 + 8, 0, 0, EVDEV_SCAN, "A");
        assert_eq!(caps.mods, CAPS);
        let shifted = plan(b'A' as u32, 30 + 8, SHIFT, 0, EVDEV_SCAN, "A");
        assert_eq!((shifted.mods, shifted.consumed), (SHIFT, SHIFT));
    }

    #[test]
    fn control_meta_synthesis_preserves_utf16_and_legacy_original() {
        let ctrl = plan(b'A' as u32, 30 + 8, CTRL | SHIFT, 0, EVDEV_SCAN, "\u{1}");
        assert_eq!(ctrl.text_kind, TEXT_SYNTHESIZED);
        assert_eq!(&ctrl.text_bytes[..ctrl.text_len as usize], b"A");
        assert_eq!(ctrl.consumed, SHIFT);
        let meta = plan(0x00c9, 0, META, 0, 0, "");
        assert_eq!(meta.base, 0x00e9);
        assert_eq!(meta.text_kind, TEXT_SYNTHESIZED);
        assert_eq!(&meta.text_bytes[..meta.text_len as usize], "é".as_bytes());
        let dead = plan(0x0100_1250, 0, 0, 0, 0, "");
        assert_eq!(
            (dead.logical, dead.key, dead.base, dead.text_kind),
            (0, 0, 0, TEXT_NONE)
        );
        let composed = plan(0, 0, 0, 0, 0, "e\u{301}");
        assert_eq!(composed.text_kind, TEXT_ORIGINAL);
        assert_eq!(composed.consumed, 0);
        let emoji = plan(0x1f600, 0, SHIFT, 0, 0, "😀");
        assert_eq!(emoji.base, 0x1f600);
        assert_eq!(emoji.text_kind, TEXT_ORIGINAL);
        assert_eq!(emoji.consumed, 0);
        let mixed = plan(b'A' as u32, 0, 0, 0, 0, "abc\u{7f}");
        assert_eq!(mixed.text_kind, TEXT_NONE);
    }

    #[test]
    fn synthesized_plans_match_real_ghostty_encoder_bytes() {
        use crate::{Shared, Size, ghostty::Backend, mutex};
        use std::sync::Arc;
        let size = Size::new(80, 25).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        let mut backend = Backend::new(size, 0, shared.clone()).unwrap();
        let take = || mutex(&shared.commands).input.drain(..).collect::<Vec<u8>>();
        let send = |backend: &mut Backend, action, p: MytermNativeKeyPlan, original: &[u8]| {
            let text = match p.text_kind {
                TEXT_ORIGINAL => original,
                TEXT_SYNTHESIZED => &p.text_bytes[..p.text_len as usize],
                _ => &[],
            };
            let rc = backend.key_input(action, p.key, p.mods, p.consumed, p.base, text);
            assert!(rc >= 0);
            take()
        };
        assert_eq!(
            send(
                &mut backend,
                1,
                plan(b'C' as u32, 46 + 8, CTRL, 0, EVDEV_SCAN, "\u{3}"),
                b"\x03"
            ),
            b"\x03"
        );
        assert_eq!(
            send(
                &mut backend,
                1,
                plan(b'A' as u32, 30 + 8, SHIFT, 0, EVDEV_SCAN, "A"),
                b"A"
            ),
            b"A"
        );
        assert_eq!(
            send(
                &mut backend,
                1,
                plan(b'X' as u32, 45 + 8, ALT, 0, EVDEV_SCAN, "x"),
                b"x"
            ),
            b"\x1bx"
        );
        backend.write(b"\x1b[?1h");
        assert_eq!(
            send(
                &mut backend,
                1,
                plan(QT_UP, 103 + 8, 0, 0, EVDEV_SCAN, ""),
                b""
            ),
            b"\x1bOA"
        );

        // Compare exact emitted bytes against the old Qt-synthesized
        // protocol fields, including Kitty press/repeat/release and AltGr.
        backend.write(b"\x1b[>3u");
        for (action, flags, text) in [
            (1, EVDEV_SCAN, "\u{3}"),
            (2, EVDEV_SCAN, "\u{3}"),
            (0, EVDEV_SCAN | RELEASE, ""),
        ] {
            let actual = send(
                &mut backend,
                action,
                plan(b'C' as u32, 46 + 8, CTRL, 0, flags, text),
                text.as_bytes(),
            );
            assert!(
                backend.key_input(
                    action,
                    GHOSTTY_KEY_C,
                    CTRL,
                    0,
                    b'c' as u32,
                    if action == 0 { b"" } else { b"c" }
                ) >= 0
            );
            assert_eq!(actual, take());
            assert!(!actual.is_empty());
        }
        let altgr = send(
            &mut backend,
            1,
            plan(
                b'Q' as u32,
                16 + 8,
                CTRL | ALT,
                1 << 8,
                EVDEV_SCAN | GROUP_SWITCH,
                "@",
            ),
            b"@",
        );
        assert!(
            backend.key_input(
                1,
                GHOSTTY_KEY_Q,
                CTRL | ALT | (1 << 8),
                CTRL | ALT,
                b'q' as u32,
                b"@"
            ) >= 0
        );
        assert_eq!(altgr, take());
    }

    #[test]
    fn ffi_rejects_invalid_slices_and_has_inline_utf8() {
        let input = MytermNativeKeyInput {
            qt_key: b'A' as u32,
            modifiers: CTRL,
            ..Default::default()
        };
        let mut output = MytermNativeKeyPlan::default();
        unsafe {
            assert_eq!(
                myterm_native_key_plan(&input, std::ptr::null(), 1, &mut output),
                0
            );
            assert_eq!(
                myterm_native_key_plan(std::ptr::null(), std::ptr::null(), 0, &mut output),
                0
            );
            assert_eq!(
                myterm_native_key_plan(&input, std::ptr::null(), 0, std::ptr::null_mut()),
                0
            );
            assert_eq!(
                myterm_native_key_plan(&input, std::ptr::null(), 0, &mut output),
                1
            );
        }
        assert_eq!(output.text_kind, TEXT_SYNTHESIZED);
        assert_eq!(&output.text_bytes[..output.text_len as usize], b"a");
    }
}
