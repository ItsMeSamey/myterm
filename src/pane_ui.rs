//! Terminal UI policy independent of Qt. Native events are normalized by the
//! thin widget adapter; selection and gesture ownership live here alone.
use crate::ghostty_ffi::*;
use crate::{
    MytermCell, MytermNotice, MytermSession, myterm_foreground_codex, myterm_input, myterm_key,
    myterm_scroll_bottom, myterm_take_notification, myterm_word_range,
};
use std::mem::MaybeUninit;
use std::time::{Duration, Instant};
const SPACER: u32 = 1 << 5;
const WRAPPED: u32 = 1 << 8;
const SHIFT: u32 = 1;
const CTRL: u32 = 2;
const ALT: u32 = 4;
const META: u32 = 8;
const LEFT: u32 = 1;
const RIGHT: u32 = 2;
const MIDDLE: u32 = 4;
const BUTTONS: [u32; 7] = [LEFT, RIGHT, MIDDLE, 8, 16, 32, 64];
const TRACKING: u32 = (1 << 4) | (1 << 5) | (1 << 6);
const MOUSE_PRESS: u32 = 1;
const MOUSE_DOUBLE: u32 = 2;
const MOUSE_MOVE: u32 = 3;
const MOUSE_RELEASE: u32 = 4;
const MOUSE_WHEEL: u32 = 5;
const MOUSE_FINISH: u32 = 6;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct MytermSelection {
    pub active: u32,
    pub anchor: u32,
    pub end: u32,
    pub dragging: u32,
    pub mode: u32,
    pub origin_first: u32,
    pub origin_last: u32,
}
impl MytermSelection {
    fn clear(&mut self) {
        *self = Self::default();
    }
    fn bounds(&self) -> (u32, u32) {
        (self.anchor.min(self.end), self.anchor.max(self.end))
    }
    fn start(&mut self, index: u32, mode: u32, bounds: (u32, u32)) {
        *self = Self {
            active: 1,
            anchor: if mode == 0 { index } else { bounds.0 },
            end: if mode == 0 { index } else { bounds.1 },
            dragging: 1,
            mode,
            origin_first: bounds.0,
            origin_last: bounds.1,
        };
    }
    fn extend(&mut self, index: u32, target: (u32, u32)) {
        if self.mode == 0 {
            self.end = index;
        } else if index < self.origin_first {
            self.anchor = self.origin_last;
            self.end = target.0;
        } else if index > self.origin_last {
            self.anchor = self.origin_first;
            self.end = target.1;
        } else {
            self.anchor = self.origin_first;
            self.end = self.origin_last;
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct MytermPaneMouseEvent {
    pub kind: u32,
    pub button: u32,
    pub buttons: u32,
    pub mods: u32,
    pub mode: u32,
    pub exited: u32,
    pub display_offset: u32,
    pub cols: u32,
    pub rows: u32,
    pub x: f64,
    pub y: f64,
    pub cell_w: u32,
    pub cell_h: u32,
    pub angle_x: i32,
    pub angle_y: i32,
    pub pixel_x: i32,
    pub pixel_y: i32,
    pub double_click_ms: u32,
    pub drag_distance: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct MytermPaneMouseReport {
    pub action: u32,
    pub button: u32,
    pub pressed: u32,
    pub mods: u32,
    pub x: f64,
    pub y: f64,
}
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct MytermPaneMousePlan {
    pub handled: u32,
    pub focus: u32,
    pub paste: u32,
    pub return_bottom: u32,
    pub scroll: i32,
    pub zoom: i32,
    pub reports: u32,
}
#[derive(Default)]
struct KeyBits([u64; 3]);
impl KeyBits {
    const LIMIT: usize = 176;
    fn get(&self, i: usize) -> bool {
        i < Self::LIMIT && self.0[i / 64] & (1 << (i % 64)) != 0
    }
    fn set(&mut self, i: usize, on: bool) {
        if i < Self::LIMIT {
            let bit = 1u64 << (i % 64);
            if on {
                self.0[i / 64] |= bit;
            } else {
                self.0[i / 64] &= !bit;
            }
        }
    }
    fn clear(&mut self) {
        self.0.fill(0);
    }
}
pub struct MytermPaneUi {
    selection: MytermSelection,
    app_buttons: u32,
    local_buttons: u32,
    active_button: u32,
    right_owned: Option<bool>,
    last_mouse: (f64, f64),
    last_double: Option<(Instant, f64, f64)>,
    wheel_app: bool,
    wheel_angle: (i32, i32),
    wheel_pixel: (i32, i32),
    keys_down: KeyBits,
    keys_reported: KeyBits,
    key_bases: [u32; 176],
}
impl Default for MytermPaneUi {
    fn default() -> Self {
        Self {
            selection: MytermSelection::default(),
            app_buttons: 0,
            local_buttons: 0,
            active_button: 0,
            right_owned: None,
            last_mouse: (0., 0.),
            last_double: None,
            wheel_app: false,
            wheel_angle: (0, 0),
            wheel_pixel: (0, 0),
            keys_down: KeyBits::default(),
            keys_reported: KeyBits::default(),
            key_bases: [0; 176],
        }
    }
}
fn override_selection(mods: u32) -> bool {
    mods & (SHIFT | CTRL) == SHIFT | CTRL
}
fn reports_mouse(mode: u32, exited: u32, mods: u32) -> bool {
    exited == 0 && !override_selection(mods) && mode & TRACKING != 0
}
fn protocol_button(button: u32) -> u32 {
    BUTTONS.iter().position(|&b| b == button).map_or(0, |i| {
        if i < 3 {
            (i + 1) as u32
        } else {
            (i + 5) as u32
        }
    })
}
fn first_button(buttons: u32) -> u32 {
    BUTTONS
        .iter()
        .copied()
        .find(|&b| buttons & b != 0)
        .unwrap_or(0)
}
fn index_at(e: &MytermPaneMouseEvent, cells: &[MytermCell]) -> u32 {
    if e.cols == 0 || e.rows == 0 || cells.is_empty() {
        return 0;
    }
    let col = ((e.x / e.cell_w.max(1) as f64) as i32).clamp(0, e.cols as i32 - 1) as usize;
    let row = ((e.y / e.cell_h.max(1) as f64) as i32).clamp(0, e.rows as i32 - 1) as usize;
    let mut idx = (row * e.cols as usize + col).min(cells.len() - 1);
    if col > 0 && cells[idx].flags & SPACER != 0 {
        idx -= 1;
    }
    idx as u32
}
fn line_range(index: u32, cols: u32, cells: &[MytermCell]) -> (u32, u32) {
    if cols == 0 || cells.is_empty() {
        return (index, index);
    }
    let cols = cols as usize;
    let mut first = index as usize / cols * cols;
    let mut last = (first + cols - 1).min(cells.len() - 1);
    while first >= cols && cells[first - 1].flags & WRAPPED != 0 {
        first -= cols;
    }
    while last + cols < cells.len() && cells[last].flags & WRAPPED != 0 {
        last += cols;
    }
    (first as u32, last as u32)
}
impl MytermPaneUi {
    fn report(
        &self,
        plan: &mut MytermPaneMousePlan,
        reports: &mut [MaybeUninit<MytermPaneMouseReport>],
        action: u32,
        button: u32,
        mods: u32,
    ) {
        let n = plan.reports as usize;
        if n >= reports.len() {
            return;
        }
        reports[n].write(MytermPaneMouseReport {
            action,
            button,
            pressed: u32::from(self.app_buttons != 0 || action == 0),
            mods,
            x: self.last_mouse.0,
            y: self.last_mouse.1,
        });
        plan.reports += 1;
    }
    fn move_selection(
        &mut self,
        index: u32,
        cols: u32,
        cells: &[MytermCell],
        word: &mut impl FnMut(u32) -> (u32, u32),
    ) {
        let bounds = match self.selection.mode {
            1 => word(index),
            2 => line_range(index, cols, cells),
            _ => (index, index),
        };
        self.selection.extend(index, bounds);
    }
    fn mouse(
        &mut self,
        e: &MytermPaneMouseEvent,
        cells: &[MytermCell],
        word: &mut impl FnMut(u32) -> (u32, u32),
        reports: &mut [MaybeUninit<MytermPaneMouseReport>],
    ) -> MytermPaneMousePlan {
        let mut plan = MytermPaneMousePlan::default();
        let kind = if e.kind == MOUSE_DOUBLE
            && (e.button != LEFT || reports_mouse(e.mode, e.exited, e.mods) || cells.is_empty())
        {
            MOUSE_PRESS
        } else {
            e.kind
        };
        if kind != MOUSE_FINISH {
            self.last_mouse = (e.x, e.y);
        }
        match kind {
            MOUSE_PRESS => {
                plan.focus = 1;
                let button = protocol_button(e.button);
                let app = button != 0
                    && (self.app_buttons != 0 || reports_mouse(e.mode, e.exited, e.mods))
                    && self.local_buttons == 0;
                if e.button == RIGHT {
                    self.right_owned = Some(app);
                }
                if app {
                    self.app_buttons |= e.button;
                    self.active_button = e.button;
                    self.last_double = None;
                    self.report(&mut plan, reports, 0, button, e.mods);
                    plan.handled = 1;
                } else {
                    self.local_buttons |= e.button;
                    if e.button == MIDDLE {
                        plan.paste = 1;
                        plan.handled = 1;
                    } else if e.button == LEFT && !cells.is_empty() {
                        let index = index_at(e, cells);
                        if e.mods & SHIFT != 0
                            && !override_selection(e.mods)
                            && self.selection.active != 0
                        {
                            self.selection.mode = 0;
                            self.selection.dragging = 1;
                            self.move_selection(index, e.cols, cells, word);
                        } else if self.last_double.is_some_and(|(time, x, y)| {
                            time.elapsed() <= Duration::from_millis(e.double_click_ms as u64)
                                && (e.x - x).abs() + (e.y - y).abs() < e.drag_distance as f64
                        }) {
                            self.last_double = None;
                            let range = line_range(index, e.cols, cells);
                            self.selection.start(index, 2, range);
                        } else {
                            self.selection.start(index, 0, (index, index));
                        }
                        plan.handled = 1;
                    }
                }
            }
            MOUSE_DOUBLE => {
                self.local_buttons |= LEFT;
                let index = index_at(e, cells);
                let bounds = word(index);
                self.selection.start(index, 1, bounds);
                self.last_double = Some((Instant::now(), e.x, e.y));
                plan.handled = 1;
            }
            MOUSE_MOVE => {
                if self.selection.dragging != 0
                    && self.local_buttons & LEFT != 0
                    && e.buttons & LEFT != 0
                {
                    self.move_selection(index_at(e, cells), e.cols, cells, word);
                    plan.handled = 1;
                } else if self.local_buttons == 0
                    && (self.app_buttons != 0
                        || (e.buttons == 0 && reports_mouse(e.mode, e.exited, e.mods)))
                {
                    self.report(
                        &mut plan,
                        reports,
                        2,
                        protocol_button(self.active_button),
                        e.mods,
                    );
                    plan.handled = 1;
                }
            }
            MOUSE_RELEASE => {
                if self.app_buttons & e.button != 0 {
                    self.app_buttons &= !e.button;
                    self.report(&mut plan, reports, 1, protocol_button(e.button), e.mods);
                    if self.active_button == e.button {
                        self.active_button = first_button(self.app_buttons);
                    }
                    plan.handled = 1;
                } else {
                    self.local_buttons &= !e.button;
                    if e.button == LEFT && self.selection.dragging != 0 {
                        self.selection.dragging = 0;
                        self.move_selection(index_at(e, cells), e.cols, cells, word);
                        plan.handled = 1;
                    }
                }
            }
            MOUSE_WHEEL => {
                let app = self.local_buttons == 0
                    && (self.app_buttons != 0 || reports_mouse(e.mode, e.exited, e.mods));
                if !app && e.mods & CTRL != 0 && !override_selection(e.mods) {
                    plan.zoom = e.angle_y.signum();
                    plan.handled = 1;
                } else {
                    if app != self.wheel_app {
                        self.wheel_angle = (0, 0);
                        self.wheel_pixel = (0, 0);
                        self.wheel_app = app;
                    }
                    self.wheel_angle.0 = self.wheel_angle.0.saturating_add(e.angle_x);
                    self.wheel_angle.1 = self.wheel_angle.1.saturating_add(e.angle_y);
                    let mut steps = (self.wheel_angle.0 / 120, self.wheel_angle.1 / 120);
                    self.wheel_angle = (self.wheel_angle.0 % 120, self.wheel_angle.1 % 120);
                    if e.angle_x == 0 && e.angle_y == 0 && (e.pixel_x != 0 || e.pixel_y != 0) {
                        let (w, h) = (e.cell_w.max(1) as i32, e.cell_h.max(1) as i32);
                        self.wheel_pixel.0 = self.wheel_pixel.0.saturating_add(e.pixel_x);
                        self.wheel_pixel.1 = self.wheel_pixel.1.saturating_add(e.pixel_y);
                        steps = (self.wheel_pixel.0 / w, self.wheel_pixel.1 / h);
                        self.wheel_pixel = (self.wheel_pixel.0 % w, self.wheel_pixel.1 % h);
                    }
                    if app {
                        for (n, pos, neg) in [(steps.1, 4, 5), (steps.0, 6, 7)] {
                            for _ in 0..n.unsigned_abs().min(32) {
                                self.report(
                                    &mut plan,
                                    reports,
                                    0,
                                    if n > 0 { pos } else { neg },
                                    e.mods,
                                );
                            }
                        }
                    } else if steps.1 != 0 {
                        self.selection.clear();
                        plan.scroll = steps.1.saturating_mul(3).clamp(-96, 96);
                    }
                    plan.handled = 1;
                }
            }
            MOUSE_FINISH => {
                while self.app_buttons != 0 {
                    let button = first_button(self.app_buttons);
                    if button == 0 {
                        break;
                    }
                    self.app_buttons &= !button;
                    self.report(&mut plan, reports, 1, protocol_button(button), e.mods);
                }
                self.app_buttons = 0;
                self.local_buttons = 0;
                self.active_button = 0;
                self.selection.dragging = 0;
            }
            _ => {}
        }
        if plan.reports != 0 && e.display_offset != 0 {
            self.selection.clear();
            plan.return_bottom = 1;
        }
        plan
    }
    fn right_mods(&self) -> u16 {
        let mut result = 0;
        for (key, bit) in [
            (GHOSTTY_KEY_SHIFT_RIGHT, 1 << 6),
            (GHOSTTY_KEY_CONTROL_RIGHT, 1 << 7),
            (GHOSTTY_KEY_ALT_RIGHT, 1 << 8),
            (GHOSTTY_KEY_META_RIGHT, 1 << 9),
        ] {
            if self.keys_down.get(key as usize) {
                result |= bit;
            }
        }
        result
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn myterm_pane_ui_new() -> *mut MytermPaneUi {
    Box::into_raw(Box::new(MytermPaneUi::default()))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_ui_free(p: *mut MytermPaneUi) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p) });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_selection(
    p: *const MytermPaneUi,
    out: *mut MytermSelection,
) -> i32 {
    let (Some(p), Some(out)) = (unsafe { p.as_ref() }, unsafe { out.as_mut() }) else {
        return 0;
    };
    *out = p.selection;
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_selection_clear(p: *mut MytermPaneUi) {
    if let Some(p) = unsafe { p.as_mut() } {
        p.selection.clear();
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_selection_fixture(
    p: *mut MytermPaneUi,
    state: *const MytermSelection,
) {
    if let (Some(p), Some(state)) = (unsafe { p.as_mut() }, unsafe { state.as_ref() }) {
        p.selection = *state;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_reset_click(p: *mut MytermPaneUi) {
    if let Some(p) = unsafe { p.as_mut() } {
        p.last_double = None;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_mouse(
    p: *mut MytermPaneUi,
    session: *mut MytermSession,
    event: *const MytermPaneMouseEvent,
    cells: *const MytermCell,
    len: usize,
    out: *mut MytermPaneMousePlan,
    reports: *mut MytermPaneMouseReport,
    capacity: usize,
) -> i32 {
    let (Some(p), Some(e), Some(out)) =
        (unsafe { p.as_mut() }, unsafe { event.as_ref() }, unsafe {
            out.as_mut()
        })
    else {
        return 0;
    };
    if capacity < 64
        || reports.is_null()
        || len > 512 * 256
        || len > 0 && cells.is_null()
        || e.cols > 512
        || e.rows > 256
    {
        return 0;
    }
    let cells = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(cells, len) }
    };
    let mut word = |i| {
        let (mut first, mut last) = (i, i);
        unsafe {
            myterm_word_range(session, i, &mut first, &mut last);
        }
        let limit = len.saturating_sub(1) as u32;
        (first.min(limit), last.min(limit))
    };
    *out = p.mouse(e, cells, &mut word, unsafe {
        std::slice::from_raw_parts_mut(reports.cast::<MaybeUninit<MytermPaneMouseReport>>(), 64)
    });
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_context_owned(
    p: *mut MytermPaneUi,
    mode: u32,
    exited: u32,
    mods: u32,
) -> i32 {
    unsafe { p.as_mut() }.map_or(0, |p| {
        i32::from(
            p.right_owned
                .take()
                .unwrap_or_else(|| reports_mouse(mode, exited, mods)),
        )
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_pointer_local(
    p: *const MytermPaneUi,
    exited: u32,
    mods: u32,
) -> i32 {
    unsafe { p.as_ref() }.map_or(0, |p| {
        i32::from(
            exited != 0 || p.local_buttons != 0 || (override_selection(mods) && p.app_buttons == 0),
        )
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_right_mods(p: *const MytermPaneUi) -> u16 {
    unsafe { p.as_ref() }.map_or(0, |p| p.right_mods())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_key_send(
    p: *mut MytermPaneUi,
    session: *mut MytermSession,
    action: u32,
    key: u32,
    mods: u16,
    consumed: u16,
    base: u32,
    text: *const u8,
    len: usize,
) -> i32 {
    let Some(p) = (unsafe { p.as_mut() }) else {
        return -1;
    };
    let rc = unsafe { myterm_key(session, action, key, mods, consumed, base, text, len) };
    if rc > 0 && key > 0 && (key as usize) < KeyBits::LIMIT {
        p.keys_down.set(key as usize, true);
        p.key_bases[key as usize] = base;
        if rc == 2 {
            p.keys_reported.set(key as usize, true);
        }
    }
    rc
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_key_release(
    p: *mut MytermPaneUi,
    session: *mut MytermSession,
    key: u32,
    mods: u16,
) -> i32 {
    let Some(p) = (unsafe { p.as_mut() }) else {
        return 0;
    };
    let i = key as usize;
    if i == 0 || i >= KeyBits::LIMIT || !p.keys_down.get(i) {
        return 0;
    }
    if p.keys_reported.get(i) {
        unsafe {
            myterm_key(
                session,
                0,
                key,
                mods,
                0,
                p.key_bases[i],
                std::ptr::null(),
                0,
            );
        }
    }
    p.keys_down.set(i, false);
    p.keys_reported.set(i, false);
    p.key_bases[i] = 0;
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_release_keys(
    p: *mut MytermPaneUi,
    session: *mut MytermSession,
) {
    let Some(p) = (unsafe { p.as_mut() }) else {
        return;
    };
    for i in 1..KeyBits::LIMIT {
        if p.keys_reported.get(i) {
            unsafe {
                myterm_key(
                    session,
                    0,
                    i as u32,
                    0,
                    0,
                    p.key_bases[i],
                    std::ptr::null(),
                    0,
                );
            }
        }
    }
    p.keys_down.clear();
    p.keys_reported.clear();
    p.key_bases.fill(0);
}
// Local shortcut policy is keyed by normalized logical keys, not Qt enum values.
pub const KEY_PROTOCOL: u32 = 0;
pub const KEY_CLOSE_EXIT: u32 = 1;
pub const KEY_GROUP_NEXT: u32 = 2;
pub const KEY_GROUP_PREV: u32 = 3;
pub const KEY_OVERVIEW: u32 = 4;
pub const KEY_CODEX_PASTE: u32 = 5;
pub const KEY_COPY: u32 = 6;
pub const KEY_PASTE: u32 = 7;
pub const KEY_PRIMARY: u32 = 8;
pub const KEY_PAGE_UP: u32 = 9;
pub const KEY_PAGE_DOWN: u32 = 10;
pub const KEY_FONT_UP: u32 = 11;
pub const KEY_FONT_DOWN: u32 = 12;
pub const KEY_IGNORE_EXIT: u32 = 13;
#[unsafe(no_mangle)]
pub extern "C" fn myterm_pane_key_policy(
    key: u32,
    mods: u32,
    scalar: u32,
    backtab: u32,
    exited: u32,
) -> u32 {
    let (ctrl, shift, alt, meta) = (
        mods & CTRL != 0,
        mods & SHIFT != 0,
        mods & ALT != 0,
        mods & META != 0,
    );
    if exited != 0 && matches!(key, GHOSTTY_KEY_ENTER | GHOSTTY_KEY_NUMPAD_ENTER) && mods & 15 == 0
    {
        return KEY_CLOSE_EXIT;
    }
    if ctrl && !alt && !meta && key == GHOSTTY_KEY_TAB {
        return if shift || backtab != 0 {
            KEY_GROUP_PREV
        } else {
            KEY_GROUP_NEXT
        };
    }
    if ctrl && !shift && !alt && !meta && key == GHOSTTY_KEY_SPACE {
        return KEY_OVERVIEW;
    }
    if ctrl && !shift && !alt && !meta && key == GHOSTTY_KEY_V {
        return KEY_CODEX_PASTE;
    }
    if ctrl && shift && key == GHOSTTY_KEY_C {
        return KEY_COPY;
    }
    if ctrl && shift && key == GHOSTTY_KEY_V {
        return KEY_PASTE;
    }
    if shift && matches!(key, GHOSTTY_KEY_INSERT | GHOSTTY_KEY_NUMPAD_INSERT) {
        return KEY_PRIMARY;
    }
    if shift && !alt && matches!(key, GHOSTTY_KEY_PAGE_UP | GHOSTTY_KEY_NUMPAD_PAGE_UP) {
        return KEY_PAGE_UP;
    }
    if shift && !alt && matches!(key, GHOSTTY_KEY_PAGE_DOWN | GHOSTTY_KEY_NUMPAD_PAGE_DOWN) {
        return KEY_PAGE_DOWN;
    }
    if ctrl && matches!(scalar, 43 | 61 | 45) {
        return if scalar == 45 {
            KEY_FONT_DOWN
        } else {
            KEY_FONT_UP
        };
    }
    if exited != 0 {
        KEY_IGNORE_EXIT
    } else {
        KEY_PROTOCOL
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn myterm_pane_modifier_only(key: u32) -> i32 {
    i32::from(matches!(
        key,
        GHOSTTY_KEY_CONTROL_LEFT
            | GHOSTTY_KEY_CONTROL_RIGHT
            | GHOSTTY_KEY_SHIFT_LEFT
            | GHOSTTY_KEY_SHIFT_RIGHT
            | GHOSTTY_KEY_ALT_LEFT
            | GHOSTTY_KEY_ALT_RIGHT
            | GHOSTTY_KEY_META_LEFT
            | GHOSTTY_KEY_META_RIGHT
            | GHOSTTY_KEY_CAPS_LOCK
            | GHOSTTY_KEY_NUM_LOCK
            | GHOSTTY_KEY_SCROLL_LOCK
    ))
}
#[repr(C)]
#[derive(Default)]
pub struct MytermOwnedBytes {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
}
impl MytermOwnedBytes {
    fn from_vec(mut data: Vec<u8>) -> Self {
        if data.is_empty() {
            return Self::default();
        }
        let result = Self {
            ptr: data.as_mut_ptr(),
            len: data.len(),
            cap: data.capacity(),
        };
        std::mem::forget(data);
        result
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_ui_bytes_free(b: MytermOwnedBytes) {
    if !b.ptr.is_null() {
        drop(unsafe { Vec::from_raw_parts(b.ptr, b.len, b.cap) });
    }
}
fn append_scalar(out: &mut String, cp: u32) {
    out.push(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER));
}
fn selection_text(selection: MytermSelection, cells: &[MytermCell], cols: usize) -> Vec<u8> {
    if selection.active == 0 || cols == 0 || cells.is_empty() {
        return Vec::new();
    }
    let (first, last) = selection.bounds();
    let first = first as usize;
    let last = (last as usize).min(cells.len() - 1);
    if first > last {
        return Vec::new();
    }
    let mut result = String::with_capacity(last - first + 1);
    for i in first..=last {
        let cell = &cells[i];
        if cell.flags & SPACER == 0 {
            append_scalar(&mut result, if cell.ch == 0 { ' ' as u32 } else { cell.ch });
            for cp in cell.combining {
                if cp != 0 {
                    append_scalar(&mut result, cp);
                }
            }
        }
        if (i + 1) % cols == 0 && i != last && cell.flags & WRAPPED == 0 {
            result.truncate(result.trim_end_matches(' ').len());
            result.push('\n');
        }
    }
    result.truncate(result.trim_end_matches(' ').len());
    result.into_bytes()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_copy(
    p: *const MytermPaneUi,
    cells: *const MytermCell,
    len: usize,
    cols: u32,
) -> MytermOwnedBytes {
    let Some(p) = (unsafe { p.as_ref() }) else {
        return MytermOwnedBytes::default();
    };
    if cells.is_null() || len > 512 * 256 || cols > 512 {
        return MytermOwnedBytes::default();
    }
    MytermOwnedBytes::from_vec(selection_text(
        p.selection,
        unsafe { std::slice::from_raw_parts(cells, len) },
        cols as usize,
    ))
}
fn paste_bytes(text: &[u8], bracketed: bool) -> Option<Vec<u8>> {
    if text.is_empty() || text.len() > 65536 {
        return None;
    }
    let mut bytes = Vec::with_capacity((text.len() + if bracketed { 12 } else { 0 }).min(65537));
    if bracketed {
        bytes.extend_from_slice(b"\x1b[200~");
        bytes.extend(text.iter().copied().filter(|&b| b != 0x1b));
        bytes.extend_from_slice(b"\x1b[201~");
    } else {
        let mut i = 0;
        while i < text.len() {
            if text[i] == b'\r' && text.get(i + 1) == Some(&b'\n') {
                bytes.push(b'\r');
                i += 2;
            } else {
                bytes.push(if text[i] == b'\n' { b'\r' } else { text[i] });
                i += 1;
            }
        }
    }
    (bytes.len() <= 65536).then_some(bytes)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_prepare_paste(
    text: *const u8,
    len: usize,
    mode: u32,
) -> MytermOwnedBytes {
    if text.is_null() || len > 65536 {
        return MytermOwnedBytes::default();
    }
    paste_bytes(
        unsafe { std::slice::from_raw_parts(text, len) },
        mode & (1 << 2) != 0,
    )
    .map_or_else(MytermOwnedBytes::default, MytermOwnedBytes::from_vec)
}
// 0=rejected, 1=accepted, 2=accepted and viewport scrolled to live bottom.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_input(
    p: *mut MytermPaneUi,
    session: *mut MytermSession,
    text: *const u8,
    len: usize,
    return_bottom: u32,
    display_offset: u32,
) -> i32 {
    let Some(p) = (unsafe { p.as_mut() }) else {
        return 0;
    };
    if text.is_null() || len == 0 || unsafe { myterm_input(session, text, len) } == 0 {
        return 0;
    }
    if return_bottom != 0 && display_offset != 0 {
        unsafe {
            myterm_scroll_bottom(session);
        }
        p.selection.clear();
        2
    } else {
        1
    }
}
fn legacy_key(
    key: u32,
    scalar: u32,
    mods: u32,
    mode: u32,
    backtab: bool,
    keypad: bool,
    text: &[u8],
) -> Vec<u8> {
    let (shift, alt, ctrl) = (mods & SHIFT != 0, mods & ALT != 0, mods & CTRL != 0);
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let (final_b, ss3) = match key {
        GHOSTTY_KEY_ARROW_UP | GHOSTTY_KEY_NUMPAD_UP => (b'A', mode & 1 != 0),
        GHOSTTY_KEY_ARROW_DOWN | GHOSTTY_KEY_NUMPAD_DOWN => (b'B', mode & 1 != 0),
        GHOSTTY_KEY_ARROW_RIGHT | GHOSTTY_KEY_NUMPAD_RIGHT => (b'C', mode & 1 != 0),
        GHOSTTY_KEY_ARROW_LEFT | GHOSTTY_KEY_NUMPAD_LEFT => (b'D', mode & 1 != 0),
        GHOSTTY_KEY_HOME | GHOSTTY_KEY_NUMPAD_HOME => (b'H', mode & 1 != 0),
        GHOSTTY_KEY_END | GHOSTTY_KEY_NUMPAD_END => (b'F', mode & 1 != 0),
        GHOSTTY_KEY_F1 => (b'P', true),
        GHOSTTY_KEY_F2 => (b'Q', true),
        GHOSTTY_KEY_F3 => (b'R', true),
        GHOSTTY_KEY_F4 => (b'S', true),
        _ => (0, false),
    };
    if final_b != 0 {
        return if modifier != 1 {
            vec![27, b'[', b'1', b';', b'0' + modifier, final_b]
        } else {
            vec![27, if ss3 { b'O' } else { b'[' }, final_b]
        };
    }
    let tilde = match key {
        GHOSTTY_KEY_INSERT | GHOSTTY_KEY_NUMPAD_INSERT => 2,
        GHOSTTY_KEY_DELETE | GHOSTTY_KEY_NUMPAD_DELETE => 3,
        GHOSTTY_KEY_PAGE_UP | GHOSTTY_KEY_NUMPAD_PAGE_UP => 5,
        GHOSTTY_KEY_PAGE_DOWN | GHOSTTY_KEY_NUMPAD_PAGE_DOWN => 6,
        GHOSTTY_KEY_F5 => 15,
        GHOSTTY_KEY_F6 => 17,
        GHOSTTY_KEY_F7 => 18,
        GHOSTTY_KEY_F8 => 19,
        GHOSTTY_KEY_F9 => 20,
        GHOSTTY_KEY_F10 => 21,
        GHOSTTY_KEY_F11 => 23,
        GHOSTTY_KEY_F12 => 24,
        _ => 0,
    };
    if tilde != 0 {
        let mut out = vec![27, b'['];
        if tilde >= 10 {
            out.push(b'0' + tilde / 10);
        }
        out.push(b'0' + tilde % 10);
        if modifier != 1 {
            out.extend_from_slice(&[b';', b'0' + modifier]);
        }
        out.push(b'~');
        return out;
    }
    if keypad && mode & 2 != 0 {
        let b = if (GHOSTTY_KEY_NUMPAD_0..=GHOSTTY_KEY_NUMPAD_9).contains(&key) {
            b'p' + (key - GHOSTTY_KEY_NUMPAD_0) as u8
        } else {
            match key {
                GHOSTTY_KEY_NUMPAD_ENTER => b'M',
                GHOSTTY_KEY_NUMPAD_DECIMAL => b'n',
                GHOSTTY_KEY_NUMPAD_ADD => b'k',
                GHOSTTY_KEY_NUMPAD_SUBTRACT => b'm',
                GHOSTTY_KEY_NUMPAD_MULTIPLY => b'j',
                GHOSTTY_KEY_NUMPAD_DIVIDE => b'o',
                _ => 0,
            }
        };
        if b != 0 {
            return vec![27, b'O', b];
        }
    }
    let mut bytes = match key {
        GHOSTTY_KEY_ENTER | GHOSTTY_KEY_NUMPAD_ENTER => vec![13],
        GHOSTTY_KEY_BACKSPACE => vec![if ctrl { 8 } else { 127 }],
        GHOSTTY_KEY_TAB => {
            if shift || backtab {
                b"\x1b[Z".to_vec()
            } else {
                vec![9]
            }
        }
        GHOSTTY_KEY_ESCAPE => vec![27],
        _ if ctrl && (GHOSTTY_KEY_A..=GHOSTTY_KEY_Z).contains(&key) => {
            vec![(key - GHOSTTY_KEY_A + 1) as u8]
        }
        _ if ctrl => match scalar {
            32 | 64 | 50 => vec![0],
            91 | 51 => vec![27],
            92 | 52 => vec![28],
            93 | 53 => vec![29],
            94 | 54 => vec![30],
            95 | 55 => vec![31],
            63 | 56 => vec![127],
            _ => text.to_vec(),
        },
        _ => text.to_vec(),
    };
    if alt && !bytes.is_empty() {
        bytes.insert(0, 27);
    }
    bytes
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_legacy_key(
    key: u32,
    scalar: u32,
    mods: u32,
    mode: u32,
    backtab: u32,
    keypad: u32,
    text: *const u8,
    len: usize,
) -> MytermOwnedBytes {
    if len > 65536 || len > 0 && text.is_null() {
        return MytermOwnedBytes::default();
    }
    let text = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(text, len) }
    };
    MytermOwnedBytes::from_vec(legacy_key(
        key,
        scalar,
        mods,
        mode,
        backtab != 0,
        keypad != 0,
        text,
    ))
}
// D-Bus dispatch stays native. Notice filtering/defaults belong to UI policy.
fn prepare_notice(n: &mut MytermNotice, foreground_codex: bool) -> bool {
    if n.kind == 2 {
        if !foreground_codex {
            return false;
        }
        n.title[..5].copy_from_slice(b"Codex");
        n.title_len = 5;
        let body = b"Codex needs attention.";
        n.body[..body.len()].copy_from_slice(body);
        n.body_len = body.len() as u32;
    }
    if n.title_len == 0 {
        n.title[..6].copy_from_slice(b"MyTerm");
        n.title_len = 6;
    }
    true
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_take_notice(
    session: *mut MytermSession,
    out: *mut MytermNotice,
) -> i32 {
    let Some(n) = (unsafe { out.as_mut() }) else {
        return 0;
    };
    while unsafe { myterm_take_notification(session, n) } != 0 {
        let codex = n.kind == 2 && unsafe { myterm_foreground_codex(session) } != 0;
        if prepare_notice(n, codex) {
            return 1;
        }
    }
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_overview_key(
    key: u32,
    mods: u32,
    backtab: u32,
    columns: i32,
    out: *mut i32,
) -> u32 {
    // Return 1=close, 2=choose, 3=cycle, 0=not handled. Columns are native geometry projection.
    if key == GHOSTTY_KEY_ESCAPE || (mods & CTRL != 0 && key == GHOSTTY_KEY_SPACE) {
        return 1;
    }
    if matches!(
        key,
        GHOSTTY_KEY_ENTER | GHOSTTY_KEY_NUMPAD_ENTER | GHOSTTY_KEY_SPACE
    ) {
        return 2;
    }
    let delta = match key {
        GHOSTTY_KEY_ARROW_LEFT => -1,
        GHOSTTY_KEY_ARROW_RIGHT => 1,
        GHOSTTY_KEY_ARROW_UP => -columns.max(1),
        GHOSTTY_KEY_ARROW_DOWN => columns.max(1),
        GHOSTTY_KEY_TAB => {
            if mods & SHIFT != 0 || backtab != 0 {
                -1
            } else {
                1
            }
        }
        _ => return 0,
    };
    if let Some(out) = unsafe { out.as_mut() } {
        *out = delta;
        3
    } else {
        0
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mouse_press_ownership_survives_modifiers_and_wheel() {
        let mut p = MytermPaneUi::default();
        let mut reports = [MaybeUninit::<MytermPaneMouseReport>::uninit(); 64];
        let cells = [MytermCell::default(); 80];
        let mut word = |i| (i, i);
        let mut e = MytermPaneMouseEvent {
            kind: MOUSE_PRESS,
            button: LEFT,
            buttons: LEFT,
            mode: TRACKING,
            cols: 80,
            rows: 1,
            cell_w: 8,
            cell_h: 16,
            ..Default::default()
        };
        assert_eq!(p.mouse(&e, &cells, &mut word, &mut reports).reports, 1);
        let press = unsafe { reports[0].assume_init() };
        assert_eq!((press.action, press.button, press.pressed), (0, 1, 1));
        e.kind = MOUSE_MOVE;
        e.mods = CTRL | SHIFT;
        e.x = 20.;
        assert_eq!(p.mouse(&e, &cells, &mut word, &mut reports).reports, 1);
        e.kind = MOUSE_RELEASE;
        e.buttons = 0;
        assert_eq!(p.mouse(&e, &cells, &mut word, &mut reports).reports, 1);
        assert_eq!(p.app_buttons, 0);
        e.kind = MOUSE_PRESS;
        e.buttons = LEFT;
        assert_eq!(p.mouse(&e, &cells, &mut word, &mut reports).reports, 0);
        assert_ne!(p.selection.active, 0);
        e.kind = MOUSE_MOVE;
        e.x = 48.;
        p.mouse(&e, &cells, &mut word, &mut reports);
        assert_eq!(p.selection.bounds(), (2, 6));
    }
    #[test]
    fn notice_and_overview_policy() {
        let mut notice = MytermNotice {
            kind: 2,
            title_len: 0,
            body_len: 0,
            title: [0; 256],
            body: [0; 2048],
        };
        assert!(!prepare_notice(&mut notice, false));
        assert!(prepare_notice(&mut notice, true));
        assert_eq!(&notice.title[..notice.title_len as usize], b"Codex");
        assert_eq!(
            &notice.body[..notice.body_len as usize],
            b"Codex needs attention."
        );
        notice.kind = 1;
        notice.title_len = 0;
        assert!(prepare_notice(&mut notice, false));
        assert_eq!(&notice.title[..notice.title_len as usize], b"MyTerm");
        let mut delta = 0;
        assert_eq!(
            unsafe { myterm_overview_key(GHOSTTY_KEY_TAB, CTRL | SHIFT, 1, 3, &mut delta) },
            3
        );
        assert_eq!(delta, -1);
        assert_eq!(
            unsafe { myterm_overview_key(GHOSTTY_KEY_ARROW_DOWN, 0, 0, 3, &mut delta) },
            3
        );
        assert_eq!(delta, 3);
    }
    #[test]
    fn clipboard_and_fallback_are_exact() {
        let cells = [
            MytermCell {
                ch: '界' as u32,
                flags: 1 << 4,
                ..Default::default()
            },
            MytermCell {
                flags: SPACER,
                ..Default::default()
            },
            MytermCell {
                ch: 32,
                ..Default::default()
            },
            MytermCell {
                ch: 65,
                ..Default::default()
            },
        ];
        let selection = MytermSelection {
            active: 1,
            end: 3,
            ..Default::default()
        };
        assert_eq!(selection_text(selection, &cells, 3), "界\nA".as_bytes());
        assert_eq!(
            paste_bytes(b"a\x1b[201~b", true).unwrap(),
            b"\x1b[200~a[201~b\x1b[201~"
        );
        assert_eq!(paste_bytes(b"a\r\nb\nc", false).unwrap(), b"a\rb\rc");
        assert_eq!(
            legacy_key(GHOSTTY_KEY_ARROW_UP, 0, CTRL, 0, false, false, &[]),
            b"\x1b[1;5A"
        );
        assert_eq!(
            legacy_key(GHOSTTY_KEY_A, 'A' as u32, CTRL, 0, false, false, &[]),
            [1]
        );
        assert_eq!(
            myterm_pane_key_policy(GHOSTTY_KEY_TAB, CTRL | SHIFT, 0, 1, 0),
            KEY_GROUP_PREV
        );
    }
}
