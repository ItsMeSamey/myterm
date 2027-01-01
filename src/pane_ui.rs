//! Terminal UI policy independent of Qt. Native events are normalized by the
//! thin widget adapter; selection and gesture ownership live here alone.
use crate::ghostty_ffi::*;
use crate::history_selection::SelectOp;
use crate::{
    MytermNotice, MytermSession, mutex, myterm_foreground_codex, myterm_input,
    myterm_scroll_bottom, myterm_take_notification,
};
use crate::ghostty::KeyAdmission;
#[cfg(test)] use crate::myterm_key;
use std::mem::MaybeUninit;
use std::time::{Duration, Instant};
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
const MOUSE_AUTOSCROLL: u32 = 7;
const WHEEL_PIXEL_SOURCE: u32 = 1;
const WHEEL_GESTURE_BEGIN: u32 = 2;
const WHEEL_GESTURE_END: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct MytermSelection {
    pub active: u32,
    pub anchor: u32,
    pub end: u32,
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
    pub wheel_flags: u32,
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
    pub generation: u64,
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
    pub projection_valid: u32,
    pub selection: MytermSelection,
    pub autoscroll: i32,
    pub refresh_required: u32,
}
#[derive(Default)]
struct KeyBits([u64; 3]);
const _: () = assert!(KeyBits::LIMIT <= 192);
impl KeyBits {
    const LIMIT: usize = GHOSTTY_KEY_PASTE as usize + 1;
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
}
pub struct MytermPaneUi {
    dragging: bool,
    pending_select: Option<(f64,f64)>,
    app_buttons: u32,
    local_buttons: u32,
    active_button: u32,
    right_owned: Option<bool>,
    last_mouse: (f64, f64),
    last_double: Option<(Instant, f64, f64)>,
    wheel_app: bool,
    wheel_zoom: bool,
    wheel_alternate: bool,
    wheel_precise: bool,
    wheel_angle: (i32, i32),
    wheel_pixel: (i32, i32),
    keys_down: KeyBits,
    keys_reported: KeyBits,
    key_bases: [u32; KeyBits::LIMIT],
}
impl Default for MytermPaneUi {
    fn default() -> Self {
        Self {
            dragging: false,
            pending_select: None,
            app_buttons: 0,
            local_buttons: 0,
            active_button: 0,
            right_owned: None,
            last_mouse: (0., 0.),
            last_double: None,
            wheel_app: false,
            wheel_zoom: false,
            wheel_alternate: false,
            wheel_precise: false,
            wheel_angle: (0, 0),
            wheel_pixel: (0, 0),
            keys_down: KeyBits::default(),
            keys_reported: KeyBits::default(),
            key_bases: [0; KeyBits::LIMIT],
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
fn index_at(e: &MytermPaneMouseEvent) -> u32 {
    if e.cols == 0 || e.rows == 0 {
        return 0;
    }
    let col = ((e.x / e.cell_w.max(1) as f64) as i32).clamp(0, e.cols as i32 - 1) as u32;
    let row = ((e.y / e.cell_h.max(1) as f64) as i32).clamp(0, e.rows as i32 - 1) as u32;
    row * e.cols + col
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
    fn drag_threshold(&self,e:&MytermPaneMouseEvent)->bool{
        self.pending_select.is_some_and(|(x,y)|(e.x-x).abs()+(e.y-y).abs()>=f64::from(e.drag_distance.max(1)))
    }
    fn lost_local_drag(&self,e:&MytermPaneMouseEvent)->bool{
        e.kind==MOUSE_MOVE&&self.dragging&&self.local_buttons&LEFT!=0&&e.buttons&LEFT==0
    }
    // Qt sends a double-click in place of the second press. Its owner
    // must agree with the other buttons and the selection lock decision.
    fn app_owns_gesture(&self, e: &MytermPaneMouseEvent) -> bool {
        self.local_buttons == 0
            && (self.app_buttons != 0 || reports_mouse(e.mode, e.exited, e.mods))
    }
    fn mouse(
        &mut self,
        e: &MytermPaneMouseEvent,
        selection_exists: bool,
        reports: &mut [MaybeUninit<MytermPaneMouseReport>],
    ) -> (MytermPaneMousePlan, SelectOp) {
        let mut op = SelectOp::None;
        let mut plan = MytermPaneMousePlan::default();
        let kind = if e.kind == MOUSE_DOUBLE
            && (e.button != LEFT
                || self.app_owns_gesture(e)
                || e.cols == 0
                || e.rows == 0)
        {
            MOUSE_PRESS
        } else {
            e.kind
        };
        if kind != MOUSE_FINISH && kind != MOUSE_AUTOSCROLL {
            self.last_mouse = (e.x, e.y);
        }
        match kind {
            MOUSE_PRESS => {
                plan.focus = 1;
                let button = protocol_button(e.button);
                let app = button != 0 && self.app_owns_gesture(e);
                if e.button == RIGHT {
                    self.right_owned = Some(app);
                }
                if app {
                    self.app_buttons |= e.button;
                    self.active_button = e.button;
                    self.last_double = None;
                    if selection_exists {op=SelectOp::Clear;}
                    self.report(&mut plan, reports, 0, button, e.mods);
                    plan.handled = 1;
                } else {
                    self.local_buttons |= e.button;
                    if e.button == MIDDLE {
                        plan.paste = 1;
                        plan.handled = 1;
                    } else if e.button == LEFT && e.cols != 0 && e.rows != 0 {
                        let index = index_at(e);
                        if e.mods & SHIFT != 0 && !override_selection(e.mods) && selection_exists {
                            self.pending_select=None;self.dragging = true;
                            op = SelectOp::Extend(index, true);
                        } else if self.last_double.is_some_and(|(time, x, y)| {
                            time.elapsed() <= Duration::from_millis(e.double_click_ms as u64)
                                && (e.x - x).abs() + (e.y - y).abs() < e.drag_distance as f64
                        }) {
                            self.last_double = None;
                            self.pending_select=None;self.dragging = true;
                            op = SelectOp::Start(index, 2);
                        } else {
                            self.dragging=false;self.pending_select=Some((e.x,e.y));
                            op=SelectOp::Arm(index);
                        }
                        plan.handled = 1;
                    }
                }
            }
            MOUSE_DOUBLE => {
                self.local_buttons |= LEFT;
                self.pending_select=None;self.dragging = true;
                op = SelectOp::Start(index_at(e), 1);
                self.last_double = Some((Instant::now(), e.x, e.y));
                plan.handled = 1;
            }
            MOUSE_MOVE => {
                if self.pending_select.is_some() {
                    if e.buttons&LEFT==0 {
                        self.pending_select=None;self.local_buttons&=!LEFT;op=SelectOp::CancelArm;
                    }else if self.drag_threshold(e){
                        self.pending_select=None;self.dragging=true;op=SelectOp::BeginDrag(index_at(e));
                    }
                    plan.handled=1;
                } else if self.lost_local_drag(e) {
                    // The release was missed. Keep the last actual
                    // selected endpoint, but retire only LEFT capture.
                    // A buttonless move must never extend/autoscroll it.
                    self.dragging=false;self.local_buttons&=!LEFT;
                    plan.handled=1;
                } else if self.dragging && self.local_buttons & LEFT != 0 && e.buttons & LEFT != 0 {
                    op = SelectOp::Extend(index_at(e), false);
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
                    if e.button==LEFT&&self.pending_select.is_some(){
                        op=if self.drag_threshold(e){SelectOp::BeginDrag(index_at(e))}else{SelectOp::CancelArm};
                        self.pending_select=None;plan.handled=1;
                    }else if e.button == LEFT && self.dragging {
                        self.dragging = false;
                        op = SelectOp::Extend(index_at(e), false);
                        plan.handled = 1;
                    }
                }
            }
            MOUSE_WHEEL => {
                let app = self.app_owns_gesture(e);
                let zoom = !app && e.mods & CTRL != 0 && !override_selection(e.mods);
                {
                    // Qt Wayland supplies both angle and pixel deltas for
                    // continuous axes *and physical wheels*. The source flag
                    // distinguishes them; application mouse reporting keeps
                    // the existing discrete protocol conversion.
                    let has_pixels = e.pixel_x != 0 || e.pixel_y != 0;
                    let has_angles = e.angle_x != 0 || e.angle_y != 0;
                    let precise = !app && (
                        (e.wheel_flags & WHEEL_PIXEL_SOURCE != 0 && (has_pixels || self.wheel_precise))
                            || (!has_angles && has_pixels)
                    );
                    if app != self.wheel_app || zoom != self.wheel_zoom || precise != self.wheel_precise
                        || e.wheel_flags & WHEEL_GESTURE_BEGIN != 0
                    {
                        self.wheel_angle = (0, 0);
                        self.wheel_pixel = (0, 0);
                        self.wheel_app = app;
                        self.wheel_zoom = zoom;
                        self.wheel_precise = precise;
                    }
                    let steps;
                    if precise || (!has_angles && has_pixels) {
                        let (w, h) = (e.cell_w.clamp(1, i32::MAX as u32) as i32,
                                      e.cell_h.clamp(1, i32::MAX as u32) as i32);
                        self.wheel_pixel.0 = self.wheel_pixel.0.saturating_add(e.pixel_x);
                        self.wheel_pixel.1 = self.wheel_pixel.1.saturating_add(e.pixel_y);
                        steps = (self.wheel_pixel.0 / w, self.wheel_pixel.1 / h);
                        self.wheel_pixel = (self.wheel_pixel.0 % w, self.wheel_pixel.1 % h);
                    } else {
                        self.wheel_angle.0 = self.wheel_angle.0.saturating_add(e.angle_x);
                        self.wheel_angle.1 = self.wheel_angle.1.saturating_add(e.angle_y);
                        steps = (self.wheel_angle.0 / 120, self.wheel_angle.1 / 120);
                        self.wheel_angle = (self.wheel_angle.0 % 120, self.wheel_angle.1 % 120);
                    }
                    if zoom {
                        // One point per complete detent (or cell-height on a
                        // continuous device), not one per fractional event.
                        plan.zoom = steps.1.clamp(-24,24);
                    } else if app {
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
                        plan.scroll = (if precise { steps.1 } else { steps.1.saturating_mul(3) }).clamp(-96, 96);
                        if self.pending_select.is_some()&&self.local_buttons&LEFT!=0 {
                            self.pending_select=None;self.dragging=true;op=SelectOp::BeginDrag(index_at(e));
                        }else if self.dragging && self.local_buttons & LEFT != 0 {
                            op = SelectOp::Extend(index_at(e), false);
                        }
                    }
                    if e.wheel_flags & WHEEL_GESTURE_END != 0 {
                        // The final update may carry real movement. Apply
                        // it above, then discard only the leftover fraction.
                        self.wheel_angle = (0, 0);
                        self.wheel_pixel = (0, 0);
                    }
                    plan.handled = 1;
                }
            }
            MOUSE_AUTOSCROLL => {
                if self.dragging && self.local_buttons & LEFT != 0 {
                    plan.scroll = if e.y < 0. {
                        1
                    } else if e.y >= f64::from(e.rows) * f64::from(e.cell_h) {
                        -1
                    } else {
                        0
                    };
                    if plan.scroll != 0 {
                        op = SelectOp::Extend(index_at(e), false);
                        plan.handled = 1;
                    }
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
                self.wheel_angle = (0,0);
                self.wheel_pixel = (0,0);
                self.wheel_app = false;
                self.wheel_zoom = false;
                self.wheel_alternate = false;
                self.wheel_precise = false;
                self.dragging = false;
                if self.pending_select.take().is_some(){op=SelectOp::CancelArm;}
            }
            _ => {}
        }
        if plan.reports != 0 && e.display_offset != 0 && matches!(kind,MOUSE_PRESS|MOUSE_DOUBLE|MOUSE_WHEEL) {
            op = SelectOp::Clear;
            plan.return_bottom = 1;
        }
        if self.dragging && self.local_buttons & LEFT != 0 {
            if e.y < 0. {
                plan.autoscroll = 1;
            } else if e.y >= f64::from(e.rows) * f64::from(e.cell_h) {
                plan.autoscroll = -1;
            }
        }
        (plan, op)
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
pub unsafe extern "C" fn myterm_pane_selection_clear(
    p: *mut MytermPaneUi,
    session: *mut MytermSession,
) {
    if let Some(p) = unsafe { p.as_mut() } {
        p.dragging = false;p.pending_select=None;
    }
    if let Some(s) = unsafe { session.as_ref() } {
        mutex(&s.terminal).selection_apply(SelectOp::Clear);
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
    if capacity < 64 || reports.is_null() || e.cols > 512 || e.rows > 256 {
        return 0;
    }
    let mut tick = *e;
    if tick.kind == MOUSE_AUTOSCROLL {
        tick.x = p.last_mouse.0;
        tick.y = p.last_mouse.1;
    }
    let e = &tick;
    if e.exited != 0 && p.app_buttons != 0 {
        p.app_buttons = 0;
        p.active_button = 0;
        if p.right_owned == Some(true) { p.right_owned = None; }
        p.wheel_app = false;
        p.wheel_angle = (0, 0);
        p.wheel_pixel = (0, 0);
    }
    // Most hover events need no terminal lock. For local selection gestures
    // use the displayed generation/geometry before mutating gesture state.
    let app = p.app_owns_gesture(e);
    let local_selection = matches!(e.kind, MOUSE_PRESS | MOUSE_DOUBLE) && e.button == LEFT && !app
        || matches!(e.kind, MOUSE_MOVE | MOUSE_RELEASE) && (p.dragging||p.pending_select.is_some())
        || e.kind == MOUSE_WHEEL && !app
        || e.kind == MOUSE_AUTOSCROLL
        || e.kind==MOUSE_FINISH&&p.pending_select.is_some();
    let session = unsafe { session.as_ref() };
    let may_report = p.app_buttons != 0 || reports_mouse(e.mode, e.exited, e.mods);
    let unowned_decision = p.local_buttons == 0
        && p.app_buttons == 0
        && matches!(e.kind, MOUSE_PRESS | MOUSE_DOUBLE | MOUSE_WHEEL);
    let mut terminal = if local_selection || unowned_decision || e.display_offset != 0 && may_report
    {
        session.map(|s| mutex(&s.terminal))
    } else {
        None
    };
    let mut presented_top = None;
    if let Some(t) = terminal.as_mut() {
        // A new button/wheel gesture must obey a mode change received since
        // the snapshot. Existing captures retain their original owner.
        if unowned_decision
            && session.is_some_and(|s| {
                let exited = s.shared.exited.load(std::sync::atomic::Ordering::Acquire) as u32;
                let mode = if t.selection_generation() != e.generation {
                    t.modes()
                } else {
                    e.mode
                };
                reports_mouse(mode, exited, e.mods) != reports_mouse(e.mode, e.exited, e.mods)
            })
        {
            return -1;
        }
        let cancel_pending=p.pending_select.is_some()&&((e.kind==MOUSE_MOVE&&e.buttons&LEFT==0)||(e.kind==MOUSE_RELEASE&&!p.drag_threshold(e)));
        // Missing release cleanup has no cell endpoint. Stale viewport
        // geometry/generation must not keep a dead local capture alive.
        let endpoint_event = !cancel_pending && !p.lost_local_drag(e) && (
            (matches!(e.kind, MOUSE_PRESS | MOUSE_DOUBLE) && e.button == LEFT && !app)
                || (matches!(e.kind, MOUSE_MOVE | MOUSE_RELEASE) && (p.dragging||p.pending_select.is_some())));
        let endpoint_after_scroll =
            (p.dragging||p.pending_select.is_some()) && (e.kind == MOUSE_WHEEL || e.kind == MOUSE_AUTOSCROLL);
        if (endpoint_event || endpoint_after_scroll) && t.selection_geometry() != (e.cols, e.rows) {
            return -1;
        }
        if endpoint_event && e.generation == 0 {
            return -1;
        }
        if endpoint_event && t.selection_generation() != e.generation {
            presented_top = t.selection_presented_top(e.generation);
            if presented_top.is_none() {
                return -1;
            }
        }
    }
    // Local selection overrides, active selection drags, zoom and real
    // application mouse tracking take priority over alternate scrolling.
    let alternate_scroll = e.kind == MOUSE_WHEEL
        && p.local_buttons == 0 && p.app_buttons == 0
        && !override_selection(e.mods) && e.mods & CTRL == 0 && e.exited == 0
        && terminal.as_ref().is_some_and(|t| t.alternate_scroll_enabled());
    if e.kind == MOUSE_WHEEL && alternate_scroll != p.wheel_alternate {
        // Do not turn a leftover fraction of ordinary scrollback movement
        // into a keypress when the application changes modes, or vice versa.
        p.wheel_alternate = alternate_scroll;
        p.wheel_angle = (0, 0);
        p.wheel_pixel = (0, 0);
    }
    let exists = terminal.as_mut().is_some_and(|t| t.selection_exists());
    let (mut plan, mut op) = p.mouse(e, exists, unsafe {
        std::slice::from_raw_parts_mut(reports.cast::<MaybeUninit<MytermPaneMouseReport>>(), 64)
    });
    if let Some(t) = terminal.as_mut() {
        if alternate_scroll && plan.scroll != 0 {
            t.alternate_scroll(plan.scroll);
            plan.scroll = 0;
            if exists {
                op = SelectOp::Clear;
            }
        }
        if plan.scroll != 0 {
            let before = t.selection_scroll_offset();
            t.scroll(Some(plan.scroll));
            if e.kind == MOUSE_AUTOSCROLL && t.selection_scroll_offset() == before {
                plan.autoscroll = 0;
            }
        }
        if op != SelectOp::None {
            if !t.selection_apply_at(op, presented_top) {
                p.dragging = false;p.pending_select=None;
                plan.autoscroll = 0;
            } else if matches!(op, SelectOp::Start(_, _)|SelectOp::Arm(_)) && presented_top.is_none() {
                t.selection_note_presented();
            }
        }
        if presented_top.is_some() {
            plan.refresh_required = 1;
        }
        if op != SelectOp::None
            && plan.scroll == 0
            && plan.return_bottom == 0
            && plan.refresh_required == 0
        {
            let q = t.selection_projection();
            plan.selection = MytermSelection {
                active: q.visible,
                anchor: q.first,
                end: q.last,
            };
            plan.projection_valid = 1;
        }
    }
    *out = plan;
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
        let prior = p.right_owned.take();
        i32::from(exited == 0 && prior.unwrap_or_else(|| reports_mouse(mode, exited, mods)))
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_scroll_thumb_allowed(
    p:*const MytermPaneUi,mode:u32,exited:u32,mods:u32
)->i32{
    unsafe{p.as_ref()}.map_or(0,|p|i32::from(p.local_buttons==0&&(exited!=0||p.app_buttons==0)&&!reports_mouse(mode,exited,mods)))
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
// One physical keypad key has two logical Ghostty identities, depending
// on NumLock and Shift. Keep the emitted identity as the held owner, rather
// than mistaking a changed logical release/repeat for a different key.
fn keypad_partner(key: u32) -> u32 {
    match key {
        GHOSTTY_KEY_NUMPAD_0 => GHOSTTY_KEY_NUMPAD_INSERT,
        GHOSTTY_KEY_NUMPAD_INSERT => GHOSTTY_KEY_NUMPAD_0,
        GHOSTTY_KEY_NUMPAD_1 => GHOSTTY_KEY_NUMPAD_END,
        GHOSTTY_KEY_NUMPAD_END => GHOSTTY_KEY_NUMPAD_1,
        GHOSTTY_KEY_NUMPAD_2 => GHOSTTY_KEY_NUMPAD_DOWN,
        GHOSTTY_KEY_NUMPAD_DOWN => GHOSTTY_KEY_NUMPAD_2,
        GHOSTTY_KEY_NUMPAD_3 => GHOSTTY_KEY_NUMPAD_PAGE_DOWN,
        GHOSTTY_KEY_NUMPAD_PAGE_DOWN => GHOSTTY_KEY_NUMPAD_3,
        GHOSTTY_KEY_NUMPAD_4 => GHOSTTY_KEY_NUMPAD_LEFT,
        GHOSTTY_KEY_NUMPAD_LEFT => GHOSTTY_KEY_NUMPAD_4,
        GHOSTTY_KEY_NUMPAD_5 => GHOSTTY_KEY_NUMPAD_BEGIN,
        GHOSTTY_KEY_NUMPAD_BEGIN => GHOSTTY_KEY_NUMPAD_5,
        GHOSTTY_KEY_NUMPAD_6 => GHOSTTY_KEY_NUMPAD_RIGHT,
        GHOSTTY_KEY_NUMPAD_RIGHT => GHOSTTY_KEY_NUMPAD_6,
        GHOSTTY_KEY_NUMPAD_7 => GHOSTTY_KEY_NUMPAD_HOME,
        GHOSTTY_KEY_NUMPAD_HOME => GHOSTTY_KEY_NUMPAD_7,
        GHOSTTY_KEY_NUMPAD_8 => GHOSTTY_KEY_NUMPAD_UP,
        GHOSTTY_KEY_NUMPAD_UP => GHOSTTY_KEY_NUMPAD_8,
        GHOSTTY_KEY_NUMPAD_9 => GHOSTTY_KEY_NUMPAD_PAGE_UP,
        GHOSTTY_KEY_NUMPAD_PAGE_UP => GHOSTTY_KEY_NUMPAD_9,
        GHOSTTY_KEY_NUMPAD_DECIMAL => GHOSTTY_KEY_NUMPAD_DELETE,
        GHOSTTY_KEY_NUMPAD_DELETE => GHOSTTY_KEY_NUMPAD_DECIMAL,
        _ => key,
    }
}

fn held_key(p: &MytermPaneUi, key: u32) -> u32 {
    if p.keys_down.get(key as usize) { return key; }
    let partner = keypad_partner(key);
    if p.keys_down.get(partner as usize) { partner } else { key }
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
    let (Some(p),Some(s)) = (unsafe { p.as_mut() },unsafe { session.as_ref() }) else { return -1; };
    if !(1..=2).contains(&action) || len > 1024 || len > 0 && text.is_null() { return -1; }
    let text = if len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(text,len) } };
    let owner = held_key(p, key);
    let i = owner as usize;
    let reported = p.keys_reported.get(i);
    let rc = {
        let mut term = mutex(&s.terminal);
        // Mode and encoding are one terminal-lock decision. A held reported
        // alias never acquires a second protocol identity or reservation.
        if reported && owner != key && term.kitty_keyboard() & 2 != 0 {
            if std::str::from_utf8(text).is_err() || text.iter().any(|b| *b < 0x20 || *b == 0x7f)
                || base != 0 && char::from_u32(base).is_none() { return -1; }
            term.key_input(action, owner, mods, consumed, p.key_bases[i], &[])
        } else {
            let admission = if !reported && key > 0 && (key as usize) < KeyBits::LIMIT {
                KeyAdmission::NewOwner
            } else { KeyAdmission::Untracked };
            term.key_input_admitted(action,key,mods,consumed,base,text,admission)
        }
    };
    if rc > 0 && key > 0 && (key as usize) < KeyBits::LIMIT && !reported {
        // Before event reporting is admitted the active logical key may
        // change. Transfer the one physical owner; never leave both held.
        if owner != key {
            p.keys_down.set(i, false);
            p.key_bases[i] = 0;
        }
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
    let owner = held_key(p, key);
    let i = owner as usize;
    if i == 0 || i >= KeyBits::LIMIT || !p.keys_down.get(i) {
        return 0;
    }
    release_key_owner(p, unsafe { session.as_ref() }, i, mods);
    1
}
fn release_key_owner(p: &mut MytermPaneUi, session: Option<&MytermSession>, i:usize, mods:u16) {
    if p.keys_reported.get(i) {
        let Some(s) = session else { return; };
        if !s.shared.stop.load(std::sync::atomic::Ordering::Acquire)
            && !s.shared.exited.load(std::sync::atomic::Ordering::Acquire)
            && mutex(&s.terminal).key_input_admitted(0,i as u32,mods,0,p.key_bases[i],&[],KeyAdmission::ReleaseOwner) <= 0 {
            // An encoder/invariant failure must not silently forget the
            // held recipient. Its next cleanup can retry; normal queue
            // backpressure is handled by the admission-time reservation.
            return;
        }
    }
    p.keys_down.set(i, false);
    p.keys_reported.set(i, false);
    p.key_bases[i] = 0;
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_release_keys(
    p: *mut MytermPaneUi,
    session: *mut MytermSession,
) {
    let Some(p) = (unsafe { p.as_mut() }) else {
        return;
    };
    let session=unsafe{session.as_ref()};
    for i in 1..KeyBits::LIMIT {
        if p.keys_down.get(i) { release_key_owner(p,session,i,0); }
    }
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
    if exited != 0
        && ((mods & 15 == 0
            && matches!(key, GHOSTTY_KEY_ENTER | GHOSTTY_KEY_NUMPAD_ENTER | GHOSTTY_KEY_ESCAPE))
            || (mods & 15 == CTRL && key == GHOSTTY_KEY_D))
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
    if ctrl && shift && !alt && !meta && key == GHOSTTY_KEY_C {
        return KEY_COPY;
    }
    if ctrl && shift && !alt && !meta && key == GHOSTTY_KEY_V {
        return KEY_PASTE;
    }
    if shift && !ctrl && !alt && !meta && matches!(key, GHOSTTY_KEY_INSERT | GHOSTTY_KEY_NUMPAD_INSERT) {
        return KEY_PRIMARY;
    }
    if shift && !alt && !meta && matches!(key, GHOSTTY_KEY_PAGE_UP | GHOSTTY_KEY_NUMPAD_PAGE_UP) {
        return KEY_PAGE_UP;
    }
    if shift && !alt && !meta && matches!(key, GHOSTTY_KEY_PAGE_DOWN | GHOSTTY_KEY_NUMPAD_PAGE_DOWN) {
        return KEY_PAGE_DOWN;
    }
    if ctrl && !alt && !meta && matches!(scalar, 43 | 61 | 45) {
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_take_title(session:*mut MytermSession,buffer:*mut u8,cap:usize)->i32{
    let Some(s)=(unsafe{session.as_ref()})else{return -1;};
    let mut title=mutex(&s.shared.title);
    if !title.changed||buffer.is_null()||cap<title.value.len(){return -1;}
    unsafe{std::ptr::copy_nonoverlapping(title.value.as_ptr(),buffer,title.value.len());}
    title.changed=false;title.value.len() as i32
}
#[unsafe(no_mangle)]
pub extern "C" fn myterm_clipboard_serial()->u64{crate::next_clipboard_serial()}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_clipboard_primary(session:*mut MytermSession,supported:u8){
    if let Some(s)=unsafe{session.as_ref()}{s.shared.clipboard_primary.store(supported!=0,std::sync::atomic::Ordering::Release);}
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_take_clipboard(
    session:*mut MytermSession, location:*mut u32, serial:*mut u64, out:*mut MytermOwnedBytes
)->i32{
    let (Some(s),Some(location),Some(serial),Some(out))=(unsafe{session.as_ref()},unsafe{location.as_mut()},unsafe{serial.as_mut()},unsafe{out.as_mut()})else{return 0;};
    *out=MytermOwnedBytes::default();
    let mut pending=mutex(&s.shared.clipboard);
    let Some(i)=pending.iter().enumerate().filter_map(|(i,item)|item.as_ref().map(|v|(i,v.serial))).min_by_key(|(_,id)|*id).map(|(i,_)|i) else{return 0;};
    let v=pending[i].take().unwrap();
    *location=i as u32;*serial=v.serial;*out=MytermOwnedBytes::from_vec(v.bytes);
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_copy(
    session: *mut MytermSession,
    out: *mut MytermOwnedBytes,
) -> u32 {
    let (Some(s), Some(out)) = (unsafe { session.as_ref() }, unsafe { out.as_mut() }) else {
        return 4;
    };
    *out = MytermOwnedBytes::default();
    match mutex(&s.terminal).selection_copy() {
        Ok(bytes) => {
            *out = MytermOwnedBytes::from_vec(bytes);
            1
        }
        Err(status) => status,
    }
}
// Xterm and the pinned Ghostty input encoder replace these potentially
// command-injecting or terminal-driver control bytes with spaces in both
// paste modes. Leave printable UTF-8, tabs and intended line breaks intact.
fn paste_char(b: u8) -> u8 {
    match b {
        0x00 | 0x08 | 0x05 | 0x04 | 0x1b | 0x7f | 0x03 | 0x1c |
        0x15 | 0x1a | 0x11 | 0x13 | 0x17 | 0x16 | 0x12 | 0x0f => b' ',
        _ => b,
    }
}
fn paste_bytes(text: &[u8], bracketed: bool) -> Option<Vec<u8>> {
    let capacity = text.len().checked_add(if bracketed { 12 } else { 0 })?;
    if text.is_empty() || capacity > crate::INPUT_LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    // Large pastes can become the PTY queue directly. Leave room for a
    // short reported press and its release while the reader is stalled.
    // Admission and wire length are unchanged, even at the input limit.
    let allocation = if capacity > crate::IDLE_INPUT_CAPACITY {
        (capacity + 2 * crate::KEY_RELEASE_BYTES).min(crate::INPUT_LIMIT)
    } else {
        capacity
    };
    bytes.try_reserve_exact(allocation).ok()?;
    if bracketed {
        bytes.extend_from_slice(b"\x1b[200~");
        bytes.extend(text.iter().copied().map(paste_char));
        bytes.extend_from_slice(b"\x1b[201~");
    } else if !text.contains(&b'\r') {
        // Without CRLF pairs every input byte produces exactly one output byte.
        bytes.extend(text.iter().map(|&b| if b == b'\n' { b'\r' } else { paste_char(b) }));
    } else {
        let mut i = 0;
        while i < text.len() {
            if text[i] == b'\r' && text.get(i + 1) == Some(&b'\n') {
                bytes.push(b'\r');
                i += 2;
            } else {
                bytes.push(if text[i] == b'\n' { b'\r' } else { paste_char(text[i]) });
                i += 1;
            }
        }
    }
    Some(bytes)
}
// Qt must not select paste framing using a render snapshot. Reading the
// clipboard may block while the PTY switches modes (or exits), so decide
// and atomically enqueue all bytes under the same live terminal lock.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_paste(
    p: *mut MytermPaneUi,
    session: *mut MytermSession,
    text: *const u8,
    len: usize,
) -> i32 {
    let (Some(p), Some(s)) = (unsafe { p.as_mut() }, unsafe { session.as_ref() }) else {
        return 0;
    };
    if text.is_null() || len == 0 || len > crate::INPUT_LIMIT {
        return 0;
    }
    let mut t = mutex(&s.terminal);
    let Some(bytes) = paste_bytes(unsafe { std::slice::from_raw_parts(text, len) }, t.bracketed_paste()) else {
        return 0;
    };
    if !s.shared.enqueue_paste(bytes) {
        return 0;
    }
    if t.display_offset() != 0 {
        t.scroll(None);
        p.dragging = false;
        p.pending_select = None;
        t.selection_apply(SelectOp::Clear);
        2
    } else {
        1
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_focus_report(session: *mut MytermSession, gained: u32) {
    if let Some(s) = unsafe { session.as_ref() } {
        mutex(&s.terminal).focus_report(gained != 0);
    }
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
        p.dragging = false;
        if let Some(s) = unsafe { session.as_ref() } {
            mutex(&s.terminal).selection_apply(SelectOp::Clear);
        }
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
        let body = b"Terminal bell (no message supplied).";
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
            if n.kind==2 {
                if let Some(s)=unsafe{session.as_ref()} {
                    let title=mutex(&s.shared.title);
                    if !title.value.is_empty() {
                        let bytes=title.value.as_bytes();
                        n.title[..bytes.len()].copy_from_slice(bytes);
                        n.title_len=bytes.len() as u32;
                    }
                }
            }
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
    fn chorded_double_click_keeps_first_button_owner() {
        for app in [true, false] {
            let mut p = MytermPaneUi::default();
            let mut reports = [MaybeUninit::uninit(); 8];
            let mut e = MytermPaneMouseEvent {
                kind: MOUSE_PRESS, button: RIGHT, buttons: RIGHT, mode: TRACKING,
                mods: if app { 0 } else { CTRL | SHIFT },
                cols: 80, rows: 24, cell_w: 8, cell_h: 16, ..Default::default()
            };
            assert_eq!(p.mouse(&e, false, &mut reports).0.reports, app as u32);
            e.kind = MOUSE_DOUBLE;
            e.button = LEFT;
            e.buttons |= LEFT;
            e.mods ^= CTRL | SHIFT;
            let (plan, op) = p.mouse(&e, false, &mut reports);
            assert_eq!(plan.reports, app as u32);
            assert_eq!(op, if app { SelectOp::None } else { SelectOp::Start(0, 1) });
            assert_eq!(p.dragging, !app);
            if app {
                let press = unsafe { reports[0].assume_init() };
                assert_eq!((press.action, press.button), (0, 1));
            }
            e.kind = MOUSE_RELEASE;
            for button in [LEFT, RIGHT] {
                e.button = button;
                e.buttons &= !button;
                assert_eq!(p.mouse(&e, false, &mut reports).0.reports, app as u32);
                if app {
                    let release = unsafe { reports[0].assume_init() };
                    assert_eq!((release.action, release.button), (1, protocol_button(button)));
                }
            }
            assert_eq!((p.local_buttons, p.app_buttons, p.dragging), (0, 0, false));
        }
    }
    #[test]
    fn mouse_press_ownership_survives_modifiers_and_wheel() {
        let mut p = MytermPaneUi::default();
        let mut reports = [MaybeUninit::<MytermPaneMouseReport>::uninit(); 64];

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
        assert_eq!(p.mouse(&e, false, &mut reports).0.reports, 1);
        let press = unsafe { reports[0].assume_init() };
        assert_eq!((press.action, press.button, press.pressed), (0, 1, 1));
        e.kind = MOUSE_MOVE;
        e.mods = CTRL | SHIFT;
        e.x = 20.;
        assert_eq!(p.mouse(&e, false, &mut reports).0.reports, 1);
        e.kind = MOUSE_RELEASE;
        e.buttons = 0;
        assert_eq!(p.mouse(&e, false, &mut reports).0.reports, 1);
        assert_eq!(p.app_buttons, 0);
        e.kind = MOUSE_PRESS;
        e.buttons = LEFT;
        assert_eq!(p.mouse(&e, false, &mut reports).0.reports, 0);
        assert!(!p.dragging&&p.pending_select.is_some());
        e.kind = MOUSE_MOVE;
        e.x = 48.;
        let (_, op) = p.mouse(&e, true, &mut reports);
        assert_eq!(op, SelectOp::BeginDrag(6));
    }
    #[test]
    fn click_is_not_selection_and_app_press_deselects(){
        let mut p=MytermPaneUi::default();let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        let mut e=MytermPaneMouseEvent{kind:MOUSE_PRESS,button:LEFT,buttons:LEFT,cols:80,rows:24,cell_w:8,cell_h:16,drag_distance:10,x:8.,y:16.,..Default::default()};
        assert_eq!(p.mouse(&e,true,&mut reports).1,SelectOp::Arm(81));
        e.kind=MOUSE_MOVE;e.x=10.;assert_eq!(p.mouse(&e,false,&mut reports).1,SelectOp::None);
        e.kind=MOUSE_RELEASE;e.buttons=0;assert_eq!(p.mouse(&e,false,&mut reports).1,SelectOp::CancelArm);
        e.kind=MOUSE_PRESS;e.buttons=LEFT;e.mode=TRACKING;e.mods=CTRL|SHIFT;
        assert_eq!(p.mouse(&e,false,&mut reports).1,SelectOp::Arm(81));
        e.kind=MOUSE_MOVE;e.x=40.;assert_eq!(p.mouse(&e,false,&mut reports).1,SelectOp::BeginDrag(85));
        e.kind=MOUSE_RELEASE;e.buttons=0;assert_eq!(p.mouse(&e,true,&mut reports).1,SelectOp::Extend(85,false));
        e.mods=0;e.kind=MOUSE_MOVE;assert_eq!(p.mouse(&e,true,&mut reports).1,SelectOp::None);
        e.kind=MOUSE_PRESS;e.buttons=LEFT;let(plan,op)=p.mouse(&e,true,&mut reports);assert_eq!((plan.reports,op),(1,SelectOp::Clear));
        e.kind=MOUSE_RELEASE;e.buttons=0;assert_eq!(p.mouse(&e,false,&mut reports).0.reports,1);
    }
    #[test]
    fn held_key_release_reservation_tracks_actual_pane_admission() {
        use crate::{Shared,Size,ghostty::Backend,KEY_RELEASE_BYTES,INPUT_LIMIT,RESPONSE_LIMIT};
        use std::sync::{Arc,Mutex};
        let size=Size::new(8,4).unwrap();
        let shared=Arc::new(Shared::new(size).unwrap());
        let mut session=MytermSession{
            terminal:Arc::new(Mutex::new(Backend::new(size,100,shared.clone()).unwrap())),
            shared:shared.clone(),worker:None,shell_pid:0,clipboard_pty_verified:false,close_identity:None,
        };
        let mut pane=MytermPaneUi::default();
        let text=std::ptr::null();
        let reserved=||mutex(&shared.commands).key_release_reserved;
        let take=||mutex(&shared.commands).input.drain(..).collect::<Vec<u8>>();
        mutex(&session.terminal).write(b"\x1b[>11u");
        unsafe {
            assert_eq!(myterm_pane_key_send(&mut pane,&mut session,1,GHOSTTY_KEY_F1,0,0,0,text,0),2);
            assert_eq!(reserved(),KEY_RELEASE_BYTES);
            assert_eq!(myterm_pane_key_send(&mut pane,&mut session,2,GHOSTTY_KEY_F1,0,0,0,text,0),2);
            assert_eq!(reserved(),KEY_RELEASE_BYTES,"repeat double-reserved");
            let first=take();
            assert_eq!(first,b"\x1b[1;1:1P\x1b[1;1:2P");
            assert!(shared.enqueue(&vec![b'x';INPUT_LIMIT],0));
            assert!(shared.enqueue(&vec![b'r';RESPONSE_LIMIT],RESPONSE_LIMIT));
            assert_eq!(myterm_pane_key_send(&mut pane,&mut session,1,GHOSTTY_KEY_F2,0,0,0,text,0),0);
            assert_eq!(reserved(),KEY_RELEASE_BYTES);
            assert!(!pane.keys_down.get(GHOSTTY_KEY_F2 as usize));
            assert_eq!(myterm_pane_key_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0),1);
            assert_eq!(reserved(),0);
            let fifo=take();
            assert_eq!(&fifo[INPUT_LIMIT+RESPONSE_LIMIT..],b"\x1b[1;1:3P");
            assert_eq!(myterm_pane_key_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0),0);
            // Focus cleanup and protocol disable both consume exact owners.
            assert_eq!(myterm_pane_key_send(&mut pane,&mut session,1,GHOSTTY_KEY_F1,0,0,0,text,0),2);
            assert_eq!(myterm_pane_key_send(&mut pane,&mut session,1,GHOSTTY_KEY_F2,0,0,0,text,0),2);
            assert_eq!(reserved(),2*KEY_RELEASE_BYTES);
            let _=take();
            mutex(&session.terminal).write(b"\x1b[<u");
            myterm_pane_release_keys(&mut pane,&mut session);
            assert_eq!(reserved(),0);assert!(take().is_empty());
            // Force an invariant violation only in the owned test: a failed
            // release must retain the recipient until the reservation is
            // restored and cleanup can emit its original release.
            mutex(&session.terminal).write(b"\x1b[>11u");
            assert_eq!(myterm_pane_key_send(&mut pane,&mut session,1,GHOSTTY_KEY_F1,0,0,0,text,0),2);
            let _=take();
            mutex(&shared.commands).key_release_reserved=0;
            assert_eq!(myterm_pane_key_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0),1);
            assert!(pane.keys_reported.get(GHOSTTY_KEY_F1 as usize));assert!(take().is_empty());
            mutex(&shared.commands).key_release_reserved=KEY_RELEASE_BYTES;
            myterm_pane_release_keys(&mut pane,&mut session);
            assert_eq!(reserved(),0);assert_eq!(take(),b"\x1b[1;1:3P");
            assert!(!pane.keys_reported.get(GHOSTTY_KEY_F1 as usize));
        }
    }

    #[test]
    fn keypad_held_protocol_owner_survives_logical_transition() {
        use crate::{Shared,Size,ghostty::Backend};
        use std::sync::{Arc,Mutex};
        let size=Size::new(8,4).unwrap();
        let shared=Arc::new(Shared::new(size).unwrap());
        let mut session=MytermSession{
            terminal:Arc::new(Mutex::new(Backend::new(size,100,shared.clone()).unwrap())),
            shared:shared.clone(),worker:None,shell_pid:0,clipboard_pty_verified:false,close_identity:None,
        };
        let take=||mutex(&shared.commands).input.drain(..).collect::<Vec<u8>>();
        let text=std::ptr::null();
        mutex(&session.terminal).write(b"\x1b[>11u");
        for (digit,nav,base) in [
            (GHOSTTY_KEY_NUMPAD_0,GHOSTTY_KEY_NUMPAD_INSERT,'0'),
            (GHOSTTY_KEY_NUMPAD_1,GHOSTTY_KEY_NUMPAD_END,'1'),
            (GHOSTTY_KEY_NUMPAD_2,GHOSTTY_KEY_NUMPAD_DOWN,'2'),
            (GHOSTTY_KEY_NUMPAD_3,GHOSTTY_KEY_NUMPAD_PAGE_DOWN,'3'),
            (GHOSTTY_KEY_NUMPAD_4,GHOSTTY_KEY_NUMPAD_LEFT,'4'),
            (GHOSTTY_KEY_NUMPAD_5,GHOSTTY_KEY_NUMPAD_BEGIN,'5'),
            (GHOSTTY_KEY_NUMPAD_6,GHOSTTY_KEY_NUMPAD_RIGHT,'6'),
            (GHOSTTY_KEY_NUMPAD_7,GHOSTTY_KEY_NUMPAD_HOME,'7'),
            (GHOSTTY_KEY_NUMPAD_8,GHOSTTY_KEY_NUMPAD_UP,'8'),
            (GHOSTTY_KEY_NUMPAD_9,GHOSTTY_KEY_NUMPAD_PAGE_UP,'9'),
            (GHOSTTY_KEY_NUMPAD_DECIMAL,GHOSTTY_KEY_NUMPAD_DELETE,'.'),
        ] {
            for (key,alt,base,other_base) in [(digit,nav,base as u32,0),(nav,digit,0,base as u32)] {
                let mut pane=MytermPaneUi::default();
                assert_eq!(keypad_partner(key),alt);
                assert_eq!(keypad_partner(alt),key);
                unsafe {
                    assert_eq!(myterm_pane_key_send(&mut pane,&mut session,1,key,0,0,base,text,0),2);
                    assert!(!take().is_empty());
                    assert_eq!(myterm_pane_key_send(&mut pane,&mut session,2,alt,0,0,other_base,text,0),2);
                    let repeated=take();
                    assert_eq!(myterm_key(&mut session,2,key,0,0,base,text,0),2);
                    assert_eq!(repeated,take(),"changed logical keypad repeat");
                    assert!(pane.keys_down.get(key as usize));
                    assert!(!pane.keys_down.get(alt as usize));
                    assert_eq!(myterm_pane_key_release(&mut pane,&mut session,alt,0),1);
                    let released=take();
                    assert_eq!(myterm_key(&mut session,0,key,0,0,base,text,0),1);
                    assert_eq!(released,take(),"changed logical keypad release");
                    assert_eq!(myterm_pane_key_release(&mut pane,&mut session,key,0),0);
                    myterm_pane_release_keys(&mut pane,&mut session);
                    assert!(take().is_empty(),"late duplicate release");
                }
            }
        }
        assert_eq!(keypad_partner(GHOSTTY_KEY_ARROW_LEFT),GHOSTTY_KEY_ARROW_LEFT);
        assert_eq!(keypad_partner(GHOSTTY_KEY_DIGIT_4),GHOSTTY_KEY_DIGIT_4);
        let mut pane=MytermPaneUi::default();
        unsafe {
            assert_eq!(myterm_pane_key_send(&mut pane,&mut session,1,GHOSTTY_KEY_NUMPAD_4,0,0,'4' as u32,text,0),2);
            assert_eq!(myterm_pane_key_send(&mut pane,&mut session,1,GHOSTTY_KEY_ARROW_LEFT,0,0,0,text,0),2);
            assert_eq!(myterm_pane_key_release(&mut pane,&mut session,GHOSTTY_KEY_ARROW_LEFT,0),1);
            assert!(pane.keys_down.get(GHOSTTY_KEY_NUMPAD_4 as usize));
            assert_eq!(myterm_pane_key_release(&mut pane,&mut session,GHOSTTY_KEY_NUMPAD_LEFT,0),1);
            let _=take();
            mutex(&session.terminal).write(b"\x1b[<u");
            assert_eq!(myterm_pane_key_send(&mut pane,&mut session,1,GHOSTTY_KEY_NUMPAD_4,32,0,'4' as u32,b"4".as_ptr(),1),1);
            assert_eq!(take(),b"4");
            assert_eq!(myterm_pane_key_send(&mut pane,&mut session,2,GHOSTTY_KEY_NUMPAD_LEFT,0,0,0,text,0),1);
            let legacy=take();
            assert_eq!(myterm_key(&mut session,2,GHOSTTY_KEY_NUMPAD_LEFT,0,0,0,text,0),1);
            assert_eq!(legacy,take());
            assert!(!legacy.is_empty());
            assert_eq!(myterm_pane_key_release(&mut pane,&mut session,GHOSTTY_KEY_NUMPAD_4,0),1);
            assert!(!pane.keys_down.get(GHOSTTY_KEY_NUMPAD_LEFT as usize));
            assert!(take().is_empty());
            // Application toggles Kitty event reporting while the physical
            // key stays down. Legacy meaning follows the live mode; the
            // originally reported owner survives until its own release.
            mutex(&session.terminal).write(b"\x1b[>11u");
            assert_eq!(myterm_pane_key_send(&mut pane,&mut session,1,GHOSTTY_KEY_NUMPAD_4,32,0,'4' as u32,text,0),2);
            let _=take();
            assert_eq!(myterm_pane_key_send(&mut pane,&mut session,2,GHOSTTY_KEY_NUMPAD_LEFT,0,0,0,b"\xff".as_ptr(),1),-1);
            assert!(take().is_empty());
            mutex(&session.terminal).write(b"\x1b[<u");
            assert_eq!(myterm_pane_key_send(&mut pane,&mut session,2,GHOSTTY_KEY_NUMPAD_LEFT,0,0,0,text,0),1);
            assert_eq!(legacy,take());
            assert!(pane.keys_reported.get(GHOSTTY_KEY_NUMPAD_4 as usize));
            assert!(!pane.keys_down.get(GHOSTTY_KEY_NUMPAD_LEFT as usize));
            mutex(&session.terminal).write(b"\x1b[>11u");
            assert_eq!(myterm_pane_key_release(&mut pane,&mut session,GHOSTTY_KEY_NUMPAD_LEFT,0),1);
            let released=take();
            assert_eq!(myterm_key(&mut session,0,GHOSTTY_KEY_NUMPAD_4,0,0,'4' as u32,text,0),1);
            assert_eq!(released,take());
            myterm_pane_release_keys(&mut pane,&mut session);
            assert!(take().is_empty());
        }
    }

    #[test]
    fn lost_local_drag_button_stops_autoscroll_and_releases_capture(){
        let mut p=MytermPaneUi::default();
        let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        let mut e=MytermPaneMouseEvent{
            kind:MOUSE_PRESS,button:LEFT,buttons:LEFT,mode:TRACKING,mods:CTRL|SHIFT,
            cols:80,rows:24,cell_w:8,cell_h:16,drag_distance:8,x:8.,y:16.,..Default::default()
        };
        assert_eq!(p.mouse(&e,false,&mut reports).1,SelectOp::Arm(81));
        e.kind=MOUSE_MOVE;e.button=0;e.x=40.;
        assert_eq!(p.mouse(&e,false,&mut reports).1,SelectOp::BeginDrag(85));
        assert!(p.dragging);
        // Qt still delivers pointer motion after losing a release (e.g.
        // capture loss). The buttons mask is authoritative, not the old
        // local selection capture. Preserve the last actual selected cell.
        e.buttons=0;e.mods=0;e.y=1000.;
        let (plan,op)=p.mouse(&e,true,&mut reports);
        assert_eq!((plan.autoscroll,p.dragging,p.local_buttons,op),
                   (0,false,0,SelectOp::None),"buttonless move retained local drag capture");
        e.kind=MOUSE_PRESS;e.button=LEFT;e.buttons=LEFT;e.y=16.;
        let (plan,op)=p.mouse(&e,true,&mut reports);
        assert_eq!((plan.reports,op),(1,SelectOp::Clear));
        assert_eq!((p.app_buttons,p.local_buttons),(LEFT,0));
        e.kind=MOUSE_RELEASE;e.buttons=0;
        assert_eq!(p.mouse(&e,false,&mut reports).0.reports,1);
        // A different captured button retains its owner until its own
        // release; losing LEFT does not cancel the entire gesture.
        e.kind=MOUSE_PRESS;e.button=LEFT;e.buttons=LEFT;e.mods=CTRL|SHIFT;e.x=8.;
        assert!(matches!(p.mouse(&e,false,&mut reports).1,SelectOp::Arm(_)));
        e.kind=MOUSE_MOVE;e.button=0;e.x=40.;
        assert!(matches!(p.mouse(&e,false,&mut reports).1,SelectOp::BeginDrag(_)));
        e.kind=MOUSE_PRESS;e.button=RIGHT;e.buttons=LEFT|RIGHT;
        assert_eq!(p.mouse(&e,true,&mut reports).0.reports,0);
        e.kind=MOUSE_MOVE;e.button=0;e.buttons=RIGHT;e.y=1000.;
        let (plan,op)=p.mouse(&e,true,&mut reports);
        assert_eq!((plan.autoscroll,p.dragging,p.local_buttons,op),(0,false,RIGHT,SelectOp::None));
        e.kind=MOUSE_RELEASE;e.button=RIGHT;e.buttons=0;
        p.mouse(&e,true,&mut reports);assert_eq!(p.local_buttons,0);
    }

    #[test]
    fn lost_local_drag_cleanup_does_not_require_stale_endpoint_geometry(){
        use crate::{Shared,Size,ghostty::Backend,MytermCell,MytermSnapshot};
        use std::sync::{Arc,Mutex};
        let size=Size::new(8,4).unwrap();
        let shared=Arc::new(Shared::new(size).unwrap());
        let mut session=MytermSession{
            terminal:Arc::new(Mutex::new(Backend::new(size,100,shared.clone()).unwrap())),
            shared:shared.clone(),worker:None,shell_pid:0,clipboard_pty_verified:false,close_identity:None,
        };
        let mut pane=MytermPaneUi::default();
        let mut plan=MytermPaneMousePlan::default();
        let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        let send=|p:&mut MytermPaneUi,s:&mut MytermSession,event:&MytermPaneMouseEvent,plan:&mut MytermPaneMousePlan,reports:&mut [MaybeUninit<MytermPaneMouseReport>;64]|unsafe{
            myterm_pane_mouse(p,s,event,plan,reports.as_mut_ptr().cast(),64)
        };
        let snapshot=|s:&MytermSession|{
            let mut t=mutex(&s.terminal);let size=t.viewport_size();
            let mut cells=vec![MytermCell::default();(size.cols*size.rows) as usize];
            let mut m=MytermSnapshot::default();
            assert_eq!(unsafe{t.snapshot(cells.as_mut_ptr(),cells.len(),&mut m)},cells.len());
            m
        };
        mutex(&session.terminal).write(b"\x1b[?1000h\x1b[?1006habcdefg");
        let m=snapshot(&session);assert_ne!(m.generation,0);assert_ne!(m.mode&TRACKING,0);
        let mut e=MytermPaneMouseEvent{
            kind:MOUSE_PRESS,button:LEFT,buttons:LEFT,mode:m.mode,mods:CTRL|SHIFT,generation:m.generation,
            cols:m.cols,rows:m.rows,cell_w:8,cell_h:16,drag_distance:8,x:8.,y:0.,..Default::default()
        };
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),1);
        e.kind=MOUSE_MOVE;e.button=0;e.x=40.;
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),1);
        assert!(pane.dragging);assert_ne!(mutex(&session.terminal).selection_projection().visible,0);
        // Native reflow invalidates presented dimensions, but cleanup is
        // not a cell endpoint operation and must never be refused.
        mutex(&session.terminal).resize(Size::new(9,4).unwrap()).unwrap();
        let before=mutex(&session.terminal).selection_projection();
        e.buttons=0;e.mods=0;e.y=1000.;
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),1,
                   "stale-geometry buttonless move refused no-endpoint cleanup");
        assert_eq!((pane.dragging,pane.local_buttons,plan.autoscroll,plan.reports),(false,0,0,0));
        assert_eq!(mutex(&session.terminal).selection_projection(),before);
        let m=snapshot(&session);assert_ne!(m.generation,e.generation);
        assert_ne!(mutex(&session.terminal).selection_projection().visible,0);
        e.kind=MOUSE_PRESS;e.button=LEFT;e.buttons=LEFT;e.x=8.;e.y=16.;
        e.generation=m.generation;e.mode=m.mode;e.cols=m.cols;e.rows=m.rows;
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),1);
        assert_eq!((pane.local_buttons,pane.app_buttons,plan.reports,plan.projection_valid,plan.selection.active),(0,LEFT,1,1,0));
        assert!(!mutex(&session.terminal).selection_exists());
        let report=unsafe{reports[0].assume_init()};
        assert_eq!((report.action,report.button,report.pressed),(0,1,1));
        // Actual live-mode encoder, with only an owned synthetic queue.
        assert_eq!(unsafe{crate::myterm_mouse(&mut session,report.action,report.button,report.mods as u16,report.pressed!=0,report.x as f32,report.y as f32,8,16)},1);
        let bytes:Vec<u8>=mutex(&shared.commands).input.drain(..).collect();
        assert_eq!(bytes,b"\x1b[<0;2;2M");
        e.kind=MOUSE_RELEASE;e.buttons=0;
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),1);
        assert_eq!((pane.app_buttons,pane.local_buttons,plan.reports),(0,0,1));
        let report=unsafe{reports[0].assume_init()};
        assert_eq!((report.action,report.button,report.pressed),(1,1,0));
        assert_eq!(unsafe{crate::myterm_mouse(&mut session,report.action,report.button,report.mods as u16,report.pressed!=0,report.x as f32,report.y as f32,8,16)},1);
        let bytes:Vec<u8>=mutex(&shared.commands).input.drain(..).collect();
        assert_eq!(bytes,b"\x1b[<0;2;2m");
    }

    #[test]
    fn stale_new_mouse_gesture_does_not_steal_app_capture() {
        use crate::{Shared, Size, ghostty::Backend};
        use std::sync::{Arc, Mutex};
        let size = Size::new(80, 24).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        let mut session = MytermSession {
            terminal: Arc::new(Mutex::new(
                Backend::new(size, 1000, shared.clone()).unwrap(),
            )),
            shared,
            worker: None,
            shell_pid: 0,
            clipboard_pty_verified: false,
            close_identity: None,
        };
        let mut pane = MytermPaneUi::default();
        let mut event = MytermPaneMouseEvent {
            kind: MOUSE_PRESS,
            button: LEFT,
            buttons: LEFT,
            cols: 80,
            rows: 24,
            cell_w: 8,
            cell_h: 16,
            ..Default::default()
        };
        event.generation = mutex(&session.terminal).selection_generation();
        mutex(&session.terminal).write(b"\x1b[?1000h\x1b[?1006h");
        let mut plan = MytermPaneMousePlan::default();
        let mut reports = [MaybeUninit::<MytermPaneMouseReport>::uninit(); 64];
        let mut send = |pane: &mut MytermPaneUi, event: &MytermPaneMouseEvent| unsafe {
            myterm_pane_mouse(
                pane,
                &mut session,
                event,
                &mut plan,
                reports.as_mut_ptr().cast(),
                64,
            )
        };
        assert_eq!(send(&mut pane, &event), -1);
        assert_eq!((pane.local_buttons, pane.app_buttons), (0, 0));
        drop(send);
        {
            let t = mutex(&session.terminal);
            event.generation = t.selection_generation();
            event.mode = t.modes();
        }
        assert_eq!(
            unsafe {
                myterm_pane_mouse(
                    &mut pane,
                    &mut session,
                    &event,
                    &mut plan,
                    reports.as_mut_ptr().cast(),
                    64,
                )
            },
            1
        );
        assert_eq!(
            (pane.local_buttons, pane.app_buttons, plan.reports),
            (0, LEFT, 1)
        );
        mutex(&session.terminal).write(b"\x1b[?1000l");
        event.kind = MOUSE_RELEASE;
        event.buttons = 0;
        assert_eq!(
            unsafe {
                myterm_pane_mouse(
                    &mut pane,
                    &mut session,
                    &event,
                    &mut plan,
                    reports.as_mut_ptr().cast(),
                    64,
                )
            },
            1
        );
        assert_eq!(
            (pane.local_buttons, pane.app_buttons, plan.reports),
            (0, 0, 1)
        );
    }
    #[test]
    fn alternate_scroll_routes_wheel_using_live_modes_and_ownership() {
        use crate::{Shared, Size, ghostty::Backend};
        use std::sync::{Arc, Mutex};
        let size = Size::new(80, 24).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        let mut session = MytermSession {
            terminal: Arc::new(Mutex::new(Backend::new(size, 1000, shared.clone()).unwrap())),
            shared: shared.clone(),
            worker: None,
            shell_pid: 0,
            clipboard_pty_verified: false,
            close_identity: None,
        };
        let mut pane = MytermPaneUi::default();
        let mut event = MytermPaneMouseEvent {
            kind: MOUSE_WHEEL, cols: 80, rows: 24, cell_w: 8, cell_h: 16,
            angle_y: 120, ..Default::default()
        };
        let mut plan = MytermPaneMousePlan::default();
        let mut reports = [MaybeUninit::<MytermPaneMouseReport>::uninit(); 64];
        // Feed real mode sequences through libghostty before each event.
        for (sequence, mods, angle, expected, scroll, report_count) in [
            (&b""[..], 0, 120, &b""[..], 3, 0),
            (&b""[..], 0, 90, &b""[..], 0, 0),
            (&b"\x1b[?1049h\x1b[?1007h"[..], 0, 30, &b""[..], 0, 0),
            (&b""[..], 0, -30, &b""[..], 0, 0),
            (&b""[..], 0, -60, &b""[..], 0, 0),
            (&b""[..], 0, 60, &b""[..], 0, 0),
            (&b""[..], 0, 120, &b"\x1b[A\x1b[A\x1b[A"[..], 0, 0),
            (&b"\x1b[?1h"[..], 0, -120, &b"\x1bOB\x1bOB\x1bOB"[..], 0, 0),
            (&b"\x1b[?1007l"[..], 0, 120, &b""[..], 3, 0),
            (&b"\x1b[?1007h"[..], CTRL|SHIFT, 120, &b""[..], 3, 0),
            (&b"\x1b[?1003h"[..], 0, 120, &b""[..], 0, 1),
            (&b"\x1b[?1003l\x1b[?1049l"[..], 0, 120, &b""[..], 3, 0),
        ] {
            {
                let mut t = mutex(&session.terminal);
                t.write(sequence);
                event.generation = t.selection_generation();
                event.mode = t.modes();
            }
            event.mods = mods;
            event.angle_y = angle;
            assert_eq!(unsafe { myterm_pane_mouse(&mut pane, &mut session, &event,
                &mut plan, reports.as_mut_ptr().cast(), 64) }, 1);
            assert_eq!((plan.scroll, plan.reports), (scroll, report_count));
            let actual: Vec<_> = mutex(&shared.commands).input.drain(..).collect();
            assert_eq!(actual.as_slice(), expected);
        }
    }
    #[test]
    fn zoom_accumulates_detents_without_leaking_across_gesture_modes() {
        let mut p=MytermPaneUi::default();
        let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        let mut e=MytermPaneMouseEvent{kind:MOUSE_WHEEL,mods:CTRL,cols:80,rows:24,cell_w:9,cell_h:20,angle_y:30,..Default::default()};
        for _ in 0..3{assert_eq!(p.mouse(&e,false,&mut reports).0.zoom,0);}
        assert_eq!(p.mouse(&e,false,&mut reports).0.zoom,1);
        e.angle_y=-240;assert_eq!(p.mouse(&e,false,&mut reports).0.zoom,-2);
        e.angle_y=90;assert_eq!(p.mouse(&e,false,&mut reports).0.zoom,0);
        // Scrolling and app reporting must not consume leftover zoom fractions.
        e.mods=0;e.angle_y=30;assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,0);
        e.mods=CTRL;e.angle_y=90;assert_eq!(p.mouse(&e,false,&mut reports).0.zoom,0);
        e.mode=TRACKING;e.angle_y=30;let plan=p.mouse(&e,false,&mut reports).0;assert_eq!((plan.zoom,plan.reports),(0,0));
        e.angle_y=90;assert_eq!(p.mouse(&e,false,&mut reports).0.reports,1);
        e.mode=0;e.angle_y=0;e.pixel_y=11;e.wheel_flags=WHEEL_PIXEL_SOURCE|WHEEL_GESTURE_BEGIN;
        assert_eq!(p.mouse(&e,false,&mut reports).0.zoom,0);
        e.wheel_flags=WHEEL_PIXEL_SOURCE;e.pixel_y=9;assert_eq!(p.mouse(&e,false,&mut reports).0.zoom,1);
        e.pixel_y=19;assert_eq!(p.mouse(&e,false,&mut reports).0.zoom,0);
        e.kind=MOUSE_FINISH;p.mouse(&e,false,&mut reports);
        e.kind=MOUSE_WHEEL;e.pixel_y=1;assert_eq!(p.mouse(&e,false,&mut reports).0.zoom,0);
    }
    #[test]
    fn continuous_pixels_and_physical_detents_keep_separate_accumulators() {
        // The flags occupy the existing C ABI alignment padding.
        assert_eq!(std::mem::offset_of!(MytermPaneMouseEvent, x),40);
        assert_eq!(std::mem::size_of::<MytermPaneMouseEvent>(),96);
        let mut p=MytermPaneUi::default();
        let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        let mut e=MytermPaneMouseEvent{kind:MOUSE_WHEEL,cols:80,rows:24,cell_w:9,cell_h:21,
            wheel_flags:WHEEL_PIXEL_SOURCE,angle_y:144,pixel_y:12,..Default::default()};
        // Actual Qt Wayland continuous event: both fields populated.
        assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,0);
        assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,1); // 24 pixels -> one row, remainder 3
        e.pixel_y=0;e.angle_y=3; // fractional pixels rounded out by Qt, keep remainder
        assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,0);
        e.pixel_y=18;e.angle_y=216;
        assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,1);
        e.pixel_y=-21;e.angle_y=-252;
        assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,-1);
        e.pixel_y=20;e.angle_y=240;assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,0);
        // Actual physical wheel v120=300 and nonzero pixel fields must
        // continue honoring the compositor's configured 2.5 multiplier.
        e.wheel_flags=0;e.pixel_y=38;e.angle_y=300;
        assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,6);
        e.pixel_y=37;assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,9);
        e.wheel_flags=WHEEL_PIXEL_SOURCE;e.pixel_y=1;e.angle_y=12;
        assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,0); // no stale 20px remainder
        e.pixel_y=19;e.angle_y=228;assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,0);
        e.wheel_flags=WHEEL_PIXEL_SOURCE|WHEEL_GESTURE_END;e.pixel_y=0;e.angle_y=0;
        assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,0);
        e.wheel_flags=WHEEL_PIXEL_SOURCE|WHEEL_GESTURE_BEGIN;e.pixel_y=19;e.angle_y=228;
        assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,0);
        e.wheel_flags=WHEEL_PIXEL_SOURCE|WHEEL_GESTURE_END;e.pixel_y=2;e.angle_y=24;
        assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,1);
        e.wheel_flags=WHEEL_PIXEL_SOURCE;e.pixel_y=1;e.angle_y=12;
        assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,0);
        // Local pixel-only devices also move one row per cell, not three.
        e.wheel_flags=0;e.angle_y=0;e.pixel_y=21;
        assert_eq!(p.mouse(&e,false,&mut reports).0.scroll,1);
        // App-owned wheel events still use the negotiated discrete protocol,
        // not local row accumulation, even for actual mixed continuous input.
        e.mode=TRACKING;e.wheel_flags=WHEEL_PIXEL_SOURCE;e.angle_y=252;e.pixel_y=21;
        let plan=p.mouse(&e,false,&mut reports).0;
        assert_eq!((plan.reports,plan.scroll),(2,0));
    }

    #[test]
    fn wheel_preserves_selection_and_extends_only_on_active_local_drag() {
        let mut p = MytermPaneUi::default();
        let mut reports = [MaybeUninit::<MytermPaneMouseReport>::uninit(); 64];
        let mut e = MytermPaneMouseEvent {
            kind: MOUSE_WHEEL,
            cols: 80,
            rows: 24,
            cell_w: 8,
            cell_h: 16,
            angle_y: 120,
            x: 16.,
            y: 16.,
            ..Default::default()
        };
        let (plan, op) = p.mouse(&e, true, &mut reports);
        assert_eq!((plan.scroll, op), (3, SelectOp::None));
        e.kind = MOUSE_PRESS;
        e.button = LEFT;
        e.buttons = LEFT;
        let (_, op) = p.mouse(&e, false, &mut reports);
        assert_eq!(op, SelectOp::Arm(82));
        e.kind = MOUSE_WHEEL;
        let (plan, op) = p.mouse(&e, true, &mut reports);
        assert_eq!((plan.scroll, op), (3, SelectOp::BeginDrag(82)));
        e.kind = MOUSE_MOVE;
        e.y = -4.;
        let (plan, op) = p.mouse(&e, true, &mut reports);
        assert_eq!((plan.autoscroll, op), (1, SelectOp::Extend(2, false)));
        e.kind = MOUSE_AUTOSCROLL;
        let (plan, op) = p.mouse(&e, true, &mut reports);
        assert_eq!((plan.scroll, op), (1, SelectOp::Extend(2, false)));
        e.kind = MOUSE_RELEASE;
        e.buttons = 0;
        let (plan, _) = p.mouse(&e, true, &mut reports);
        assert_eq!(plan.autoscroll, 0);
        assert!(!p.dragging);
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
            b"Terminal bell (no message supplied)."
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
    fn plain_paste_matches_crlf_path_for_all_other_bytes() {
        let text: Vec<_> = (0..=255).filter(|&b| b != b'\r').collect();
        let plain = paste_bytes(&text, false).unwrap();
        let mut mixed = text.clone();
        mixed.extend_from_slice(b"\r\n");
        let normalized = paste_bytes(&mixed, false).unwrap();
        assert_eq!(plain, normalized[..text.len()]);
        assert_eq!(plain[b'\n' as usize], b'\r');
        assert_eq!(normalized[text.len()..], [b'\r']);
    }

    #[test]
    fn backpressured_paste_keeps_storage_for_the_next_key_pair() {
        let shared = crate::Shared::new(crate::Size::new(80, 24).unwrap()).unwrap();
        let text = vec![b'p'; 48 * 1024];
        for bracketed in [false, true] {
            let bytes = paste_bytes(&text, bracketed).unwrap();
            let allocation = bytes.as_ptr();
            let capacity = bytes.capacity();
            assert!(shared.enqueue_paste(bytes));
            // The child has not read any of the paste yet.
            assert!(shared.enqueue_reported_key(b"\x1b[97;1:1u"));
            assert!(shared.enqueue_held_key_release(b"\x1b[97;1:3u"));
            let mut q = mutex(&shared.commands);
            assert_eq!(q.input.capacity(), capacity);
            assert_eq!(q.input.as_slices().0.as_ptr(), allocation);
            let mut output = Vec::new();
            q.write_input(&mut output, true).unwrap();
            let mut expected = paste_bytes(&text, bracketed).unwrap();
            expected.extend_from_slice(b"\x1b[97;1:1u\x1b[97;1:3u");
            assert_eq!(output, expected);
            assert_eq!(q.input.capacity(), 0);
        }
    }

    #[test]
    fn paste_and_focus_reports_use_live_terminal_modes_and_queue_limits() {
        use crate::{Shared, Size, ghostty::Backend};
        use std::sync::{Arc, Mutex};
        let size = Size::new(80, 24).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        let mut session = MytermSession {
            terminal: Arc::new(Mutex::new(Backend::new(size, 1000, shared.clone()).unwrap())),
            shared: shared.clone(),
            worker: None,
            shell_pid: 0,
            clipboard_pty_verified: false,
            close_identity: None,
        };
        let mut pane = MytermPaneUi::default();
        let text = b"a\r\nb\n\x1b[201~\x03\x00\t\xc3\xa9";
        let drain = || -> Vec<u8> { mutex(&shared.commands).input.drain(..).collect() };
        // The GUI has no mode input any more: each action gets current mode
        // directly, even if no viewport snapshot has ever been taken.
        mutex(&session.terminal).write(b"\x1b[?2004h\x1b[?1004h");
        assert_eq!(unsafe { myterm_pane_paste(&mut pane, &mut session, text.as_ptr(), text.len()) }, 1);
        unsafe { myterm_pane_focus_report(&mut session, 1); }
        assert_eq!(drain(), b"\x1b[200~a\r\nb\n [201~  \t\xc3\xa9\x1b[201~\x1b[I");
        mutex(&session.terminal).write(b"\x1b[?2004l");
        assert_eq!(unsafe { myterm_pane_paste(&mut pane, &mut session, text.as_ptr(), text.len()) }, 1);
        unsafe { myterm_pane_focus_report(&mut session, 0); }
        assert_eq!(drain(), b"a\rb\r [201~  \t\xc3\xa9\x1b[O");
        // Full input queue must reject the entire paste, never send partial
        // framing. Focus responses can still use their reserved bytes.
        assert!(shared.enqueue(&vec![b'x'; crate::INPUT_LIMIT], 0));
        mutex(&session.terminal).write(b"\x1b[?2004h");
        assert_eq!(unsafe { myterm_pane_paste(&mut pane, &mut session, text.as_ptr(), text.len()) }, 0);
        unsafe { myterm_pane_focus_report(&mut session, 1); }
        let queued = drain();
        assert_eq!(queued.len(), crate::INPUT_LIMIT + 3);
        assert!(queued[..crate::INPUT_LIMIT].iter().all(|&b| b == b'x'));
        assert_eq!(&queued[crate::INPUT_LIMIT..], b"\x1b[I");
        mutex(&session.terminal).write(b"\x1b[?1004l");
        unsafe { myterm_pane_focus_report(&mut session, 0); }
        assert!(drain().is_empty());
        // Frame overhead is included in the bounded caller budget.
        let limit = vec![b'z'; crate::INPUT_LIMIT - 12];
        assert_eq!(unsafe { myterm_pane_paste(&mut pane, &mut session, limit.as_ptr(), limit.len()) }, 1);
        assert_eq!(drain().len(), crate::INPUT_LIMIT);
        let oversized = vec![b'z'; crate::INPUT_LIMIT - 11];
        assert_eq!(unsafe { myterm_pane_paste(&mut pane, &mut session, oversized.as_ptr(), oversized.len()) }, 0);
        assert!(drain().is_empty());
        shared.exited.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(unsafe { myterm_pane_paste(&mut pane, &mut session, text.as_ptr(), text.len()) }, 0);
        assert!(drain().is_empty());
    }
    #[test]
    fn exited_close_keys_never_intercept_live_terminal_protocol() {
        for (key, mods) in [
            (GHOSTTY_KEY_ENTER, 0), (GHOSTTY_KEY_NUMPAD_ENTER, 0),
            (GHOSTTY_KEY_ESCAPE, 0), (GHOSTTY_KEY_D, CTRL),
        ] {
            assert_eq!(myterm_pane_key_policy(key, mods, 0, 0, 0), KEY_PROTOCOL);
            assert_eq!(myterm_pane_key_policy(key, mods, 0, 0, 1), KEY_CLOSE_EXIT);
        }
        for (key, mods) in [
            (GHOSTTY_KEY_ENTER, SHIFT), (GHOSTTY_KEY_ESCAPE, CTRL),
            (GHOSTTY_KEY_D, 0), (GHOSTTY_KEY_D, CTRL | SHIFT),
        ] { assert_eq!(myterm_pane_key_policy(key, mods, 0, 0, 1), KEY_IGNORE_EXIT); }
        assert_eq!(myterm_pane_key_policy(GHOSTTY_KEY_C, CTRL | SHIFT, 0, 0, 1), KEY_COPY);
        assert_eq!(myterm_pane_key_policy(GHOSTTY_KEY_PAGE_UP, SHIFT, 0, 0, 1), KEY_PAGE_UP);
    }

    #[test]
    fn clipboard_and_fallback_are_exact() {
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
