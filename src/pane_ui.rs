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
const DEFERRED_LOCAL:u32=1<<31;
const PASTE_CAPTURED:u32=1<<30;
const PREPLANNED_ZOOM:u32=1<<29;
const DEFER_VISUAL_ZOOM:u32=1<<28;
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
    pub protocol_cell_w: u32,
    pub protocol_cell_h: u32,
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
const SELECTION_PROJECTION_CLEAR:u32=2;
const MOUSE_REFRESH_QUEUED_SCROLL:u32=2;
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
    pending_arm_epoch: Option<u64>,
    release_buffers: [Option<PointerStorage>; 7],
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
            pending_arm_epoch: None,
            release_buffers: std::array::from_fn(|_| None),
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
#[derive(Clone,Copy)]
struct PointerState {
    dragging: bool,
    pending_select: Option<(f64,f64)>,
    pending_arm_epoch: Option<u64>,
    app_buttons: u32,
    local_buttons: u32,
    active_button: u32,
    right_owned: Option<bool>,
    last_mouse: (f64,f64),
    last_double: Option<(Instant,f64,f64)>,
    wheel_app: bool,
    wheel_zoom: bool,
    wheel_alternate: bool,
    wheel_precise: bool,
    wheel_angle: (i32,i32),
    wheel_pixel: (i32,i32),
}
impl MytermPaneUi {
    fn pointer_state(&self)->PointerState{PointerState{dragging:self.dragging,pending_select:self.pending_select,pending_arm_epoch:self.pending_arm_epoch,app_buttons:self.app_buttons,local_buttons:self.local_buttons,active_button:self.active_button,right_owned:self.right_owned,last_mouse:self.last_mouse,last_double:self.last_double,wheel_app:self.wheel_app,wheel_zoom:self.wheel_zoom,wheel_alternate:self.wheel_alternate,wheel_precise:self.wheel_precise,wheel_angle:self.wheel_angle,wheel_pixel:self.wheel_pixel}}
    fn restore_pointer(&mut self,v:PointerState){self.dragging=v.dragging;self.pending_select=v.pending_select;self.pending_arm_epoch=v.pending_arm_epoch;self.app_buttons=v.app_buttons;self.local_buttons=v.local_buttons;self.active_button=v.active_button;self.right_owned=v.right_owned;self.last_mouse=v.last_mouse;self.last_double=v.last_double;self.wheel_app=v.wheel_app;self.wheel_zoom=v.wheel_zoom;self.wheel_alternate=v.wheel_alternate;self.wheel_precise=v.wheel_precise;self.wheel_angle=v.wheel_angle;self.wheel_pixel=v.wheel_pixel;}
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
                let missing=self.app_buttons&!e.buttons;
                if missing!=0{
                    for button in BUTTONS {
                        if missing&button!=0{
                            self.app_buttons&=!button;
                            self.report(&mut plan,reports,1,protocol_button(button),e.mods);
                        }
                    }
                    if self.active_button&missing!=0{self.active_button=first_button(self.app_buttons);}
                    plan.handled=1;
                } else {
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
        let mut terminal=mutex(&s.terminal);
        s.shared.frontend_view_epoch.fetch_add(1,std::sync::atomic::Ordering::Release);
        terminal.selection_apply(SelectOp::Clear);
    }
}
/// Hide/overview is visual retirement, never a reason to wait for the worker.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_selection_clear_deferred(
    p:*mut MytermPaneUi,session:*mut MytermSession,
){
    use std::sync::atomic::Ordering;
    if let Some(p)=unsafe{p.as_mut()}{p.dragging=false;p.pending_select=None;p.pending_arm_epoch=None;}
    if let Some(s)=unsafe{session.as_ref()}{
        s.shared.frontend_view_epoch.fetch_add(1,Ordering::AcqRel);
        s.shared.frontend_pointer_clear.store(true,Ordering::Release);
        if let Ok(mut terminal)=s.terminal.try_lock(){terminal.retire_pointer_clear();}
        else{s.shared.command.signal();}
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
    let frozen_local=tick.mode&DEFERRED_LOCAL!=0;
    let paste_captured=tick.mode&PASTE_CAPTURED!=0;
    let preplanned_zoom=tick.mode&PREPLANNED_ZOOM!=0;
    let defer_visual_zoom=tick.mode&DEFER_VISUAL_ZOOM!=0;
    tick.mode&=!(DEFERRED_LOCAL|PASTE_CAPTURED|PREPLANNED_ZOOM|DEFER_VISUAL_ZOOM);
    if let Some(s)=unsafe{session.as_ref()}{
        let committed=s.shared.frontend_mode.load(std::sync::atomic::Ordering::Acquire);
        let unowned=p.local_buttons==0&&p.app_buttons==0&&matches!(tick.kind,MOUSE_PRESS|MOUSE_DOUBLE|MOUSE_WHEEL);
        if frozen_local&&p.app_buttons!=0{
            s.shared.snapshot_waiting.store(true,std::sync::atomic::Ordering::SeqCst);
            return 3;
        }
        if !frozen_local&&unowned&&reports_mouse(committed,tick.exited,tick.mods)!=reports_mouse(tick.mode,tick.exited,tick.mods){
            // Presented route stale. Retain exact physical event in Qt and
            // arm the existing actual model-unlock readiness. Do not claim
            // capture or send to a newly different mode/session.
            s.shared.snapshot_waiting.store(true,std::sync::atomic::Ordering::SeqCst);
            return -1;
        }
        tick.mode=if frozen_local{committed&!(TRACKING|(1<<13))}else{committed};
    }
    // Pure zoom was logically planned at acceptance and only its visual
    // font change was deferred. Do not touch the newer wheel remainder.
    if preplanned_zoom {
        if !frozen_local||tick.kind!=MOUSE_WHEEL||!(-24..=24).contains(&tick.angle_y){return 0;}
        *out=MytermPaneMousePlan{handled:1,zoom:tick.angle_y,..Default::default()};
        return 1;
    }
    if tick.kind == MOUSE_AUTOSCROLL {
        tick.x = p.last_mouse.0;
        tick.y = p.last_mouse.1;
    }
    let e = &tick;
    if (e.exited != 0||unsafe{session.as_ref()}.is_some_and(|s|s.shared.exited.load(std::sync::atomic::Ordering::Acquire))) && p.app_buttons != 0 {
        p.app_buttons = 0;
        p.release_buffers = std::array::from_fn(|_| None);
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
    let unowned_decision = p.local_buttons == 0
        && p.app_buttons == 0
        && matches!(e.kind, MOUSE_PRESS | MOUSE_DOUBLE | MOUSE_WHEEL);
    let alternate_snapshot=!frozen_local&&e.kind==MOUSE_WHEEL&&e.mode&(1<<13)!=0&&!app&&p.local_buttons==0&&p.app_buttons==0&&!override_selection(e.mods)&&e.mods&CTRL==0;
    let needs_local=local_selection&&!alternate_snapshot&&e.kind!=MOUSE_FINISH;
    // Unowned ordinary wheel planning needs no model-dependent endpoint.
    // Keep actual selection drags/arms and all wire mouse routes unchanged.
    let pure_wheel=e.kind==MOUSE_WHEEL&&!app&&!alternate_snapshot&&p.local_buttons==0&&p.app_buttons==0
        &&p.pending_select.is_none()&&!p.dragging&&e.exited==0
        &&session.is_some_and(|s|!s.shared.exited.load(std::sync::atomic::Ordering::Acquire)&&!s.shared.stop.load(std::sync::atomic::Ordering::Acquire));
    let pure_zoom=pure_wheel&&e.mods&CTRL!=0&&!override_selection(e.mods);
    let pure_scroll=pure_wheel&&!pure_zoom;
    let mut terminal = if needs_local {
        if let Some(s)=session{
            s.shared.snapshot_waiting.store(true,std::sync::atomic::Ordering::SeqCst);
            match s.terminal.try_lock(){
                Ok(t)=>{s.shared.snapshot_waiting.store(false,std::sync::atomic::Ordering::SeqCst);Some(t)}
                Err(std::sync::TryLockError::Poisoned(e))=>{s.shared.snapshot_waiting.store(false,std::sync::atomic::Ordering::SeqCst);Some(e.into_inner())}
                Err(std::sync::TryLockError::WouldBlock)=>{
                    // Qt already owns this frozen, non-preplanned zoom.
                    // Its angles are still unconsumed; a busy replay must
                    // leave the fractional state and retry result unchanged.
                    if !pure_wheel||(frozen_local&&pure_zoom){return 3;}None
                }
            }
        }else{None}
    } else {None};
    // Lock available + empty (including inflight) FIFO is the ordinary
    // no-extra-hop fast path. Otherwise scroll shares exact wire order.
    let queue_scroll=pure_scroll&&(terminal.is_none()||session.is_some_and(|s|!mutex(&s.shared.commands).frontend.is_empty()));
    let queued_zoom=pure_zoom&&(terminal.is_none()||defer_visual_zoom);
    let mut presented_top = None;
    if let Some(t) = terminal.as_mut() {
        // A new button/wheel gesture must obey a mode change received since
        // the snapshot. Existing captures retain their original owner.
        if !frozen_local&&unowned_decision
            && session.is_some_and(|s| {
                let exited = s.shared.exited.load(std::sync::atomic::Ordering::Acquire) as u32;
                let mode = t.modes();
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
    let alternate_scroll = !frozen_local&&e.kind == MOUSE_WHEEL
        && p.local_buttons == 0 && p.app_buttons == 0
        && !override_selection(e.mods) && e.mods & CTRL == 0 && e.exited == 0
        && terminal.as_ref().map_or(alternate_snapshot,|t|t.alternate_scroll_enabled());
    // Roll back only copy-sized pointer state on refusal, never clone key
    // arrays or release buffers. No capture escapes this ABI before admission.
    let before=p.pointer_state();
    if e.kind == MOUSE_WHEEL && alternate_scroll != p.wheel_alternate {
        // Do not turn a leftover fraction of ordinary scrollback movement
        // into a keypress when the application changes modes, or vice versa.
        p.wheel_alternate = alternate_scroll;
        p.wheel_angle = (0, 0);
        p.wheel_pixel = (0, 0);
    }
    let admitted_mode=terminal.as_ref().map_or(e.mode,|t|t.modes());
    let exists = terminal.as_mut().is_some_and(|t| t.selection_exists());
    if !needs_local&&(app||alternate_scroll||p.app_buttons!=0){terminal=None;}
    let (mut plan, mut op) = p.mouse(e, exists, unsafe {
        std::slice::from_raw_parts_mut(reports.cast::<MaybeUninit<MytermPaneMouseReport>>(), 64)
    });
    if paste_captured{plan.paste=0;}
    if queue_scroll&&!alternate_scroll {
        debug_assert!(op==SelectOp::None&&plan.reports==0&&plan.zoom==0);
        if plan.scroll!=0 {
            let s=session.expect("live pure scroll");
            let view=s.shared.frontend_view_epoch.load(std::sync::atomic::Ordering::Acquire);
            // Same FIFO view epoch as wire input. It is an ordered local
            // scroll, not a later out-of-band selection override at replay.
            if !post_frontend(s,FrontendEvent::ViewScroll{lines:plan.scroll,view},0,0){
                p.restore_pointer(before);*out=MytermPaneMousePlan{handled:1,..Default::default()};return 2;
            }
            // Accepted local intent, not a new rendered offset or pixels.
            // The frontend may reveal the current authoritative thumb now;
            // only the real worker snapshot can move it.
            plan.refresh_required=MOUSE_REFRESH_QUEUED_SCROLL;
        }
        *out=plan;return 1;
    }
    if queued_zoom {
        debug_assert!(op==SelectOp::None&&plan.reports==0&&plan.scroll==0);
        // Keep accepted wheel fractions exact even while font application
        // must wait for the ongoing model publication/older visual work.
        *out=plan;return if plan.zoom!=0{4}else{1};
    }
    if let Some(s)=session{
        let add=p.app_buttons & !before.app_buttons;
        let use_=before.app_buttons & !p.app_buttons;
        let encoded_scroll=if alternate_scroll{plan.scroll}else{0};
        if plan.reports!=0 || encoded_scroll!=0 || add!=0 || use_!=0 {
            let scroll_bottom=plan.return_bottom!=0;
            let clear=scroll_bottom||encoded_scroll!=0||matches!(e.kind,MOUSE_PRESS|MOUSE_DOUBLE)&&add!=0;
            let view=s.shared.frontend_view_epoch.load(std::sync::atomic::Ordering::Acquire);
            if !admit_pointer(s,p,e,&plan,reports,encoded_scroll,add,use_,admitted_mode,view,scroll_bottom,clear){
                p.restore_pointer(before);
                // A rejected event changes neither local ownership nor the
                // visible selection. Qt beeps once, no geometry-refresh retry.
                *out=MytermPaneMousePlan{handled:1,..Default::default()};
                return 2;
            }
            if encoded_scroll!=0{plan.scroll=0;}
            if clear{
                op=SelectOp::None;
                plan.projection_valid=SELECTION_PROJECTION_CLEAR;
                plan.selection=MytermSelection::default();
            }
            plan.return_bottom=0;
            // Reports remain informational for projection/testing; Qt never dispatches them.
        }
    }
    if e.kind==MOUSE_FINISH&&op==SelectOp::CancelArm {
        if let (Some(s),Some(view))=(session,p.pending_arm_epoch.take()){
            s.shared.frontend_arm_cancel.fetch_max(view,std::sync::atomic::Ordering::AcqRel);
            s.shared.command.signal();
        }
        op=SelectOp::None;
    }
    if let Some(t) = terminal.as_mut() {
        // A delayed focus finish may retire only its own armed selection.
        if op==SelectOp::CancelArm && session.is_some_and(|s|p.pending_arm_epoch!=Some(s.shared.frontend_view_epoch.load(std::sync::atomic::Ordering::Acquire))){op=SelectOp::None;}
        if op==SelectOp::CancelArm || p.pending_select.is_none(){p.pending_arm_epoch=None;}
        // Later explicit pointer/scroll intent owns the view.
        if op!=SelectOp::None||plan.scroll!=0{if let Some(s)=session{
            s.shared.frontend_view_epoch.fetch_add(1,std::sync::atomic::Ordering::Release);
        }}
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
            if matches!(op,SelectOp::Arm(_)) && p.pending_select.is_some(){
                p.pending_arm_epoch=session.map(|s|s.shared.frontend_view_epoch.load(std::sync::atomic::Ordering::Acquire));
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
pub unsafe extern "C" fn myterm_pane_pointer_route(p:*const MytermPaneUi,s:*const MytermSession,kind:u32,mods:u32)->u32{
    let (Some(p),Some(s))=(unsafe{p.as_ref()},unsafe{s.as_ref()})else{return 0;};
    let mode=s.shared.frontend_mode.load(std::sync::atomic::Ordering::Acquire);
    let exited=s.shared.exited.load(std::sync::atomic::Ordering::Acquire) as u32;
    let alternate=kind==MOUSE_WHEEL&&mode&(1<<13)!=0&&p.local_buttons==0&&p.app_buttons==0
        &&!override_selection(mods)&&mods&CTRL==0&&exited==0;
    mode|((alternate||p.local_buttons==0&&(p.app_buttons!=0||reports_mouse(mode,exited,mods))) as u32)<<31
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
    let mut term=mutex(&s.terminal);
    key_send_locked(p,&mut term,action,key,mods,consumed,base,text,true)
}
fn key_send_locked(p:&mut MytermPaneUi,term:&mut crate::ghostty::Backend,
    action:u32,key:u32,mods:u16,consumed:u16,base:u32,text:&[u8],follow_view:bool)->i32 {
    let owner = held_key(p, key);
    let i = owner as usize;
    let reported = p.keys_reported.get(i);
    let rc = {
        // Mode and encoding are one terminal-lock decision. A held reported
        // alias never acquires a second protocol identity or reservation.
        if reported && owner != key && term.kitty_keyboard() & 2 != 0 {
            if std::str::from_utf8(text).is_err() || text.iter().any(|b| *b < 0x20 || *b == 0x7f)
                || base != 0 && char::from_u32(base).is_none() { return -1; }
            term.key_input_admitted_view(action,owner,mods,consumed,p.key_bases[i],&[],KeyAdmission::Untracked,follow_view)
        } else {
            let admission = if !reported && key > 0 && (key as usize) < KeyBits::LIMIT {
                KeyAdmission::NewOwner
            } else { KeyAdmission::Untracked };
            term.key_input_admitted_view(action,key,mods,consumed,base,text,admission,follow_view)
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
// Exact existing protocol owner semantics, with the worker already holding
// the terminal model. Do not retire a reported owner until its reservation
// has been consumed by the encoder, even after mode or keypad alias changes.
fn release_locked(p:&mut MytermPaneUi,term:&mut crate::ghostty::Backend,i:usize,mods:u16)->bool {
    if !p.keys_down.get(i){return true;}
    if p.keys_reported.get(i)
        && term.key_input_admitted(0,i as u32,mods,0,p.key_bases[i],&[],KeyAdmission::ReleaseOwner)<=0 {
        return false;
    }
    p.keys_down.set(i,false);p.keys_reported.set(i,false);p.key_bases[i]=0;
    true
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
// Only ordinary frontend admissions use this FIFO. The model/encoder and
// protocol key ownership remain on the existing PTY worker, never a Qt job.
const FRONTEND_EVENTS:usize=4096;
pub(super) enum FrontendEvent {
    Key{action:u32,key:u32,mods:u16,consumed:u16,base:u32,text:Vec<u8>,protocol_valid:bool,
        logical:u32,scalar:u32,legacy_mods:u32,backtab:bool,keypad:bool,fallback:Option<Vec<u8>>,view:u64},
    Release{key:u32,mods:u16},
    Focus{gained:bool,count:u64},
    Raw{bytes:Vec<u8>,bottom:bool,clear:bool,view:u64},
    Paste{bytes:Vec<u8>,view:u64},
    PendingPaste{token:u64,bytes:Option<Vec<u8>>,view:u64,deadline:Instant,expired:bool},
    Pointer{data:PointerBatch,add:usize,release:usize},
    ViewScroll{lines:i32,view:u64},
}
impl FrontendEvent {
    fn bytes(&self)->usize{match self{
        Self::Key{text,fallback,..}=>text.len()+fallback.as_ref().map_or(0,Vec::len),
        Self::Raw{bytes,..}|Self::Paste{bytes,..}=>bytes.len(),Self::PendingPaste{bytes,..}=>bytes.as_ref().map_or(0,Vec::len),Self::Pointer{data,..}=>data.charge,_=>0}}
}
#[derive(Default)]
pub(super) struct FrontendQueue {
    pending:std::collections::VecDeque<FrontendEvent>,
    bytes:usize, reserved:usize, pointer_reserved:usize, inflight:bool, last_focus:Option<bool>,
    // Retain the exact accepted head if refusal has no byte readiness edge.
    // New real admissions rearm it, with one explicit mailbox fault per head.
    blocked_empty:bool,
    retry_at:Option<Instant>,
}
impl FrontendQueue {
    pub(super) fn is_empty(&self)->bool{self.pending.is_empty()&&!self.inflight}
    fn reserve_admission(&mut self,event_bytes:usize,reserve_add:usize,reserve_use:usize,pointer_add:usize,pointer_use:usize,controlled:bool)->bool{
        let Some(reserved)=self.reserved.checked_add(reserve_add).and_then(|x|x.checked_sub(reserve_use)) else{return false;};
        let Some(bytes)=self.bytes.checked_add(event_bytes) else{return false;};
        let Some(pointer_reserved)=self.pointer_reserved.checked_add(pointer_add*128).and_then(|x|x.checked_sub(pointer_use*128)) else{return false;};
        if bytes+pointer_reserved>crate::INPUT_LIMIT{return false;}
        // Preserve one control slot beyond ordinary admission and reserve an
        // eventual release slot for every accepted distinct physical down.
        let limit=FRONTEND_EVENTS-usize::from(!controlled);
        let used=self.pending.len()+usize::from(self.inflight)+reserved;
        if used>=limit{return false;}
        // Reserve release/control storage now, not on the matching key up.
        let needed=used+1+usize::from(!controlled);
        if needed>self.pending.capacity() && self.pending.try_reserve_exact(needed-self.pending.len()).is_err(){return false;}
        true
    }
    fn submit(&mut self,event:FrontendEvent,reserve_add:usize,reserve_use:usize)->bool{
        let (pa,pu)=match &event{FrontendEvent::Pointer{add,release,..}=>(*add,*release),_=>(0,0)};
        let controlled=matches!(event,FrontendEvent::Release{..}|FrontendEvent::Focus{..})||pu!=0;
        if !self.reserve_admission(event.bytes(),reserve_add,reserve_use,pa,pu,controlled){return false;}
        self.bytes+=event.bytes();self.reserved=self.reserved+reserve_add-reserve_use;
        self.pointer_reserved=self.pointer_reserved+pa*128-pu*128;
        self.pending.push_back(event);true
    }
    fn focus(&mut self,gained:bool,reserve_use:usize)->bool{
        if self.last_focus==Some(gained){return if reserve_use==0{true}else{self.submit(FrontendEvent::Focus{gained,count:1},0,reserve_use)};}
        // Consecutive actual focus transitions can be represented exactly as
        // an alternating run, preventing focus churn from consuming the
        // emergency slot while the worker waits for its model.
        if let Some(FrontendEvent::Focus{count,..})=self.pending.back_mut(){
            let Some(next)=count.checked_add(1) else{return false;};
            let Some(reserved)=self.reserved.checked_sub(reserve_use) else{return false;};
            *count=next;self.reserved=reserved;self.last_focus=Some(gained);return true;
        }
        if self.submit(FrontendEvent::Focus{gained,count:1},0,reserve_use){
            self.last_focus=Some(gained);true
        }else{false}
    }
    pub(super) fn retry_delay_ms(&self)->Option<i32>{
        let unresolved=match self.pending.front(){Some(FrontendEvent::PendingPaste{bytes:None,deadline,..})=>Some(*deadline),_=>None};
        let next=self.retry_at.into_iter().chain(unresolved).min();
        next.map(|at|at.saturating_duration_since(Instant::now()).as_millis().saturating_add(1).min(i32::MAX as u128) as i32)
    }
    fn take(&mut self)->Option<FrontendEvent>{
        let now=Instant::now();
        if self.retry_at.is_some_and(|at|at>now){return None;}
        if let Some(FrontendEvent::PendingPaste{bytes,deadline,expired,..})=self.pending.front_mut(){
            if bytes.is_none(){
                if *deadline>now{return None;}
                *bytes=Some(Vec::new());*expired=true;
            }
        }
        self.retry_at=None;
        debug_assert!(!self.inflight);
        let event=self.pending.pop_front()?;self.inflight=true;Some(event)
    }
    fn finish(&mut self,event:FrontendEvent,done:bool){
        debug_assert!(self.inflight);
        self.inflight=false;
        if done{
            self.blocked_empty=false;
            self.bytes-=event.bytes();
            if self.pending.is_empty()&&self.reserved==0&&self.pending.capacity()>64{
                self.pending=std::collections::VecDeque::new();
            }
        }else{self.pending.push_front(event);}
    }
}
// Mouse encoder reports are at most 128 bytes; a finish drains at most
// seven physical buttons. Allocate each owner's release buffer before down.
const POINTER_RELEASE_CAP:usize=7*128;
#[derive(Clone,Copy)]
struct PointerContract{mode:u32,cols:u32,rows:u32,w:u32,h:u32,cell_w:u32,cell_h:u32}
struct PointerStorage{reports:Vec<(MytermPaneMouseReport,PointerContract)>,bytes:Vec<u8>,owner:Option<PointerContract>}
impl PointerStorage{
    fn new(report_capacity:usize,byte_capacity:usize)->Option<Self>{
        let mut reports=Vec::new();reports.try_reserve_exact(report_capacity).ok()?;
        let mut bytes=Vec::new();bytes.try_reserve_exact(byte_capacity).ok()?;
        Some(Self{reports,bytes,owner:None})
    }
}
struct PointerBatch{
    storage:PointerStorage,mode:u32,
    scroll:i32,charge:usize,cursor:usize,prepared:bool,failures:u32,
    view:u64,bottom:bool,clear:bool,
}
fn admit_pointer(s:&MytermSession,p:&mut MytermPaneUi,
    e:&MytermPaneMouseEvent,plan:&MytermPaneMousePlan,reports:*mut MytermPaneMouseReport,scroll:i32,add:u32,use_:u32,
    mode:u32,view:u64,bottom:bool,clear:bool)->bool{
    use std::sync::atomic::Ordering::Acquire;
    if s.shared.stop.load(Acquire)||s.shared.exited.load(Acquire){return false;}
    let na=add.count_ones() as usize;let nu=use_.count_ones() as usize;
    let max_bytes=if scroll!=0{scroll.unsigned_abs().min(96) as usize*3}else{plan.reports as usize*128};
    let w=if e.protocol_cell_w!=0{e.protocol_cell_w}else{e.cell_w.max(1)};
    let h=if e.protocol_cell_h!=0{e.protocol_cell_h}else{e.cell_h.max(1)};
    let current=PointerContract{mode,cols:e.cols,rows:e.rows,w,h,cell_w:e.cell_w.max(1),cell_h:e.cell_h.max(1)};
    let valid=|c:PointerContract|c.cols>0&&c.cols<=512&&c.rows>0&&c.rows<=256&&c.w>0&&c.w<=4096&&c.h>0&&c.h<=4096;
    if scroll==0&&!valid(current)&&nu==0{return false;}
    // Resolve all owned releases before taking their reserved buffer.
    let mut release_contracts:[Option<PointerContract>;7]=[None;7];
    for (i,b) in BUTTONS.iter().enumerate(){if use_&b!=0{
        let Some(c)=p.release_buffers[i].as_ref().and_then(|x|x.owner)else{return false;};
        release_contracts[i]=Some(c);
    }}
    let mut q=mutex(&s.shared.commands);
    if q.closed||!q.frontend.reserve_admission(max_bytes,na,nu,na,nu,nu!=0){return false;}
    let mut new_buffers:[Option<PointerStorage>;7]=std::array::from_fn(|_|None);
    for (i,b) in BUTTONS.iter().enumerate(){if add&b!=0{
        let Some(mut buf)=PointerStorage::new(7,POINTER_RELEASE_CAP)else{return false;};buf.owner=Some(current);new_buffers[i]=Some(buf);
    }}
    let release_index=BUTTONS.iter().position(|b|use_&b!=0);
    let mut storage=if let Some(i)=release_index{
        let Some(buf)=p.release_buffers[i].take()else{return false;};buf
    }else{
        let Some(buf)=PointerStorage::new(plan.reports as usize,max_bytes)else{return false;};buf
    };
    assert!(storage.bytes.capacity()>=max_bytes&&storage.reports.capacity()>=plan.reports as usize);
    let r=unsafe{std::slice::from_raw_parts(reports,plan.reports as usize)};
    for x in r{
        let contract=if x.action==GHOSTTY_MOUSE_ACTION_RELEASE{
            let i=BUTTONS.iter().position(|b|protocol_button(*b)==x.button).expect("owned release report");
            release_contracts[i].expect("reserved owner contract")
        }else{current};
        storage.reports.push((*x,contract));
    }
    let view=if clear||bottom{s.shared.frontend_view_epoch.fetch_add(1,std::sync::atomic::Ordering::AcqRel).wrapping_add(1)}else{view};
    let data=PointerBatch{storage,mode,scroll,charge:max_bytes,cursor:0,prepared:false,failures:0,view,bottom,clear};
    let wake=q.frontend.is_empty()||q.frontend.blocked_empty;
    assert!(q.frontend.submit(FrontendEvent::Pointer{data,add:na,release:nu},na,nu));
    // Publish only after successful FIFO admission and before releasing the
    // queue lock. The clear is an accepted selection owner, not a view epoch.
    if clear{s.shared.frontend_pointer_clear.store(true,std::sync::atomic::Ordering::Release);}
    for (i,b) in BUTTONS.iter().enumerate(){
        if use_&b!=0{p.release_buffers[i]=None;}
        if add&b!=0{p.release_buffers[i]=new_buffers[i].take();}
    }
    q.input_epoch=q.input_epoch.wrapping_add(1);drop(q);if wake{s.shared.command.signal();}true
}
impl PointerBatch{
    fn encode(&mut self,t:&mut crate::ghostty::Backend)->bool{
        if self.prepared{return true;}
        if self.scroll!=0{
            let seq=[27,if self.mode&1!=0{b'O'}else{b'['},if self.scroll>0{b'A'}else{b'B'}];
            for _ in 0..self.scroll.unsigned_abs().min(96){self.storage.bytes.extend_from_slice(&seq);}
        }else{
            while let Some((x,c))=self.storage.reports.get(self.cursor){
                let px=(x.x*c.w as f64/c.cell_w as f64) as f32;
                let py=(x.y*c.h as f64/c.cell_h as f64) as f32;
                let bytes=&mut self.storage.bytes;
                let result=t.pointer_encode_contract(c.mode,c.cols,c.rows,c.w,c.h,x.action,x.button,x.mods as u16,x.pressed!=0,px,py,|b|{bytes.extend_from_slice(b);true});
                if result<0{t.reset_mouse_encoder();self.failures=self.failures.saturating_add(1);return false;}
                self.cursor+=1;
            }
        }
        self.prepared=true;true
    }
}
fn copy_input(data:*const u8,len:usize,max:usize)->Option<Vec<u8>>{
    if len>max||len>0&&data.is_null(){return None;}
    let mut out=Vec::new();out.try_reserve_exact(len).ok()?;
    if len!=0{out.extend_from_slice(unsafe{std::slice::from_raw_parts(data,len)});}
    Some(out)
}
fn post_frontend(s:&MytermSession, event:FrontendEvent,add:usize,use_:usize)->bool{
    post_frontend_with_key_clear(s,event,add,use_,false)
}
fn post_frontend_with_key_clear(s:&MytermSession,event:FrontendEvent,add:usize,use_:usize,clear:bool)->bool{
    use std::sync::atomic::Ordering::{Acquire,AcqRel,Release};
    if s.shared.stop.load(Acquire)||s.shared.exited.load(Acquire){return false;}
    let mut q=mutex(&s.shared.commands);
    if q.closed{return false;}
    let wake=q.frontend.is_empty()||q.frontend.blocked_empty;
    if !q.frontend.submit(event,add,use_){drop(q);if wake{s.shared.command.signal();}return false;}
    // The accepted key owns the old selection before the worker can take
    // this FIFO entry. Rejected admission never changes selection/view.
    if clear{
        let Some(FrontendEvent::Key{view,..})=q.frontend.pending.back_mut() else{unreachable!("key clear requires an admitted key")};
        *view=s.shared.frontend_view_epoch.fetch_add(1,AcqRel).wrapping_add(1);
        s.shared.frontend_pointer_clear.store(true,Release);
    }
    q.input_epoch=q.input_epoch.wrapping_add(1);
    drop(q);if wake{s.shared.command.signal();}true
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_post_key(p:*mut MytermPaneUi,s:*mut MytermSession,
    action:u32,key:u32,mods:u16,consumed:u16,base:u32,text:*const u8,len:usize,
    logical:u32,scalar:u32,legacy_mods:u32,backtab:u32,keypad:u32,fallback:*const u8,fallback_len:usize,selection_active:u32)->i32{
    let (Some(p),Some(s))=(unsafe{p.as_mut()},unsafe{s.as_ref()})else{return 0;};
    if !(1..=2).contains(&action){return 0;}
    if len>0&&text.is_null()||fallback_len>0&&fallback.is_null(){return 0;}
    let protocol_valid=len<=1024;
    // An invalid/oversize protocol request previously fell back only in
    // legacy mode. Preserve its full eligible legacy bytes, and avoid
    // charging the normal same original text twice.
    let same=protocol_valid&&len==fallback_len&&(len==0||unsafe{std::slice::from_raw_parts(text,len)==std::slice::from_raw_parts(fallback,fallback_len)});
    let Some(text)=copy_input(text,if protocol_valid{len}else{0},1024)else{return 0;};
    let fallback=if same{None}else{let Some(f)=copy_input(fallback,fallback_len,crate::INPUT_LIMIT)else{return 0;};Some(f)};
    let owner=held_key(p,key);let tracked=key>0&&(key as usize)<KeyBits::LIMIT;
    let new=tracked&&!p.keys_down.get(owner as usize);
    // Only a known normalized nonmodifier key can retire the displayed
    // selection at admission. Unknown/invalid protocol requests keep the
    // existing worker-side legacy/encoder decision.
    let clear=selection_active!=0&&tracked&&logical>0&&(logical as usize)<KeyBits::LIMIT
        &&myterm_pane_modifier_only(logical)==0&&myterm_pane_modifier_only(key)==0
        &&protocol_valid&&std::str::from_utf8(&text).is_ok()
        &&!text.iter().any(|b|*b<0x20||*b==0x7f)&&(base==0||char::from_u32(base).is_some());
    if !post_frontend_with_key_clear(s,FrontendEvent::Key{action,key,mods,consumed,base,text,protocol_valid,logical,scalar,
        legacy_mods,backtab:backtab!=0,keypad:keypad!=0,fallback,view:s.shared.frontend_view_epoch.load(std::sync::atomic::Ordering::Acquire)},usize::from(new),0,clear){return 0;}
    if tracked{
        if owner!=key{p.keys_down.set(owner as usize,false);}
        p.keys_down.set(key as usize,true);
    }
    if clear{
        p.dragging=false;p.pending_select=None;p.pending_arm_epoch=None;
        return 2;
    }
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_retire_local_selection(p:*mut MytermPaneUi){
    if let Some(p)=unsafe{p.as_mut()}{p.dragging=false;p.pending_select=None;p.pending_arm_epoch=None;}
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_post_release(p:*mut MytermPaneUi,s:*mut MytermSession,key:u32,mods:u16)->i32{
    let (Some(p),Some(s))=(unsafe{p.as_mut()},unsafe{s.as_ref()})else{return 0;};
    let owner=held_key(p,key);if owner==0||!p.keys_down.get(owner as usize){return 0;}
    if !post_frontend(s,FrontendEvent::Release{key,mods},0,1){return -1;}
    p.keys_down.set(owner as usize,false);1
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_post_focus(p:*mut MytermPaneUi,s:*mut MytermSession,gained:u32)->i32{
    let (Some(p),Some(s))=(unsafe{p.as_mut()},unsafe{s.as_ref()})else{return 0;};
    use std::sync::atomic::Ordering::Acquire;
    if s.shared.stop.load(Acquire)||s.shared.exited.load(Acquire){return 0;}
    let use_=if gained==0{(1..KeyBits::LIMIT).filter(|&i|p.keys_down.get(i)).count()}else{0};
    let mut q=mutex(&s.shared.commands);
    let wake=q.frontend.is_empty()||q.frontend.blocked_empty;
    if q.closed||!q.frontend.focus(gained!=0,use_){drop(q);if wake{s.shared.command.signal();}return 0;}
    if gained==0{p.keys_down=KeyBits::default();}
    q.input_epoch=q.input_epoch.wrapping_add(1);drop(q);if wake{s.shared.command.signal();}1
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_post_raw(s:*mut MytermSession,data:*const u8,len:usize,bottom:u32,clear:u32)->i32{
    let Some(s)=(unsafe{s.as_ref()})else{return 0;};
    let Some(bytes)=copy_input(data,len,crate::INPUT_LIMIT)else{return 0;};if bytes.is_empty(){return 0;}
    post_frontend(s,FrontendEvent::Raw{bytes,bottom:bottom!=0,clear:clear!=0,view:s.shared.frontend_view_epoch.load(std::sync::atomic::Ordering::Acquire)},0,0) as i32
}
// Reserve chronological intent before reading potentially reentrant Qt
// clipboard. Unresolved head is not consumed and needs no idle polling.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_reserve_paste(s:*mut MytermSession)->u64{
    let Some(s)=(unsafe{s.as_ref()})else{return 0;};
    use std::sync::atomic::Ordering::Acquire;
    if s.shared.stop.load(Acquire)||s.shared.exited.load(Acquire){return 0;}
    let mut q=mutex(&s.shared.commands);
    let token=q.input_epoch.wrapping_add(1).max(1);
    if q.closed||!q.frontend.submit(FrontendEvent::PendingPaste{token,bytes:None,view:s.shared.frontend_view_epoch.load(Acquire),deadline:Instant::now()+Duration::from_secs(2),expired:false},0,0){return 0;}
    q.input_epoch=token;drop(q);s.shared.command.signal();token
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_resolve_paste(s:*mut MytermSession,token:u64,data:*const u8,len:usize)->i32{
    let Some(s)=(unsafe{s.as_ref()})else{return 0;};
    let bytes=copy_input(data,len,crate::INPUT_LIMIT);
    let mut q=mutex(&s.shared.commands);
    let Some(i)=q.frontend.pending.iter().position(|e|matches!(e,FrontendEvent::PendingPaste{token:t,bytes:None,..} if *t==token))else{return -1;};
    let timely=matches!(&q.frontend.pending[i],FrontendEvent::PendingPaste{deadline,..} if *deadline>Instant::now());
    let accepted=timely&&bytes.as_ref().is_some_and(|b|q.frontend.bytes+q.frontend.pointer_reserved+b.len()<=crate::INPUT_LIMIT);
    let bytes=if accepted{bytes.unwrap()}else{Vec::new()};
    q.frontend.bytes+=bytes.len();
    if let FrontendEvent::PendingPaste{bytes:slot,expired,..}=&mut q.frontend.pending[i]{*slot=Some(bytes);*expired=!timely;}
    q.input_epoch=q.input_epoch.wrapping_add(1);
    drop(q);s.shared.command.signal();if timely{i32::from(accepted)}else{-1}
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_pane_post_paste(s:*mut MytermSession,data:*const u8,len:usize)->i32{
    let Some(s)=(unsafe{s.as_ref()})else{return 0;};
    let Some(bytes)=copy_input(data,len,crate::INPUT_LIMIT)else{return 0;};if bytes.is_empty(){return 0;}
    post_frontend(s,FrontendEvent::Paste{bytes,view:s.shared.frontend_view_epoch.load(std::sync::atomic::Ordering::Acquire)},0,0) as i32
}
pub(super) fn drain_frontend(shared:&crate::Shared,terminal:&std::sync::Mutex<crate::ghostty::Backend>,
    owners:&mut MytermPaneUi){
    // No queue lock is held while waiting for the model or encoding. One
    // worker owns protocol state; a refused byte admission keeps its exact
    // front event for a later real PTY/command wake, not a polling retry.
    let cancel=shared.frontend_arm_cancel.swap(0,std::sync::atomic::Ordering::AcqRel);
    if cancel!=0{
        let _wake=crate::SnapshotUnlockWake(shared);let mut t=mutex(terminal);
        if cancel==shared.frontend_view_epoch.load(std::sync::atomic::Ordering::Acquire){t.selection_apply(SelectOp::CancelArm);}
    }
    // A visually retired selection has no wire batch; still retire its
    // exact published owner before an empty FIFO returns.
    if shared.frontend_pointer_clear.load(std::sync::atomic::Ordering::Acquire){
        let _wake=crate::SnapshotUnlockWake(shared);let mut term=mutex(terminal);
        if term.retire_pointer_clear(){shared.signal_render();}
    }
    for _ in 0..64 {
        let (mut event,attempt_epoch)={
            let mut q=mutex(&shared.commands);
            let Some(event)=q.frontend.take()else{return;};(event,q.input_epoch)
        };
        let _wake=crate::SnapshotUnlockWake(shared);
        let mut term=mutex(terminal);
        if shared.stop.load(std::sync::atomic::Ordering::Acquire){
            drop(term);mutex(&shared.commands).frontend.finish(event,false);return;
        }
        if term.retire_pointer_clear(){shared.signal_render();}
        let mut accepted=true;let mut done=true;let mut visual=false;let mut retry=None;let mut pointer_fault=false;
        let current_view=shared.frontend_view_epoch.load(std::sync::atomic::Ordering::Acquire);
        match &mut event{
            FrontendEvent::Key{action,key,mods,consumed,base,text,protocol_valid,logical,scalar,legacy_mods,backtab,keypad,fallback,view}=>{
                let owns_view=*view==current_view;
                let rc=if *protocol_valid{key_send_locked(owners,&mut term,*action,*key,*mods,*consumed,*base,text,owns_view)}else{-1};
                if rc==0{done=false;}
                else if rc<0&&term.kitty_keyboard()==0{
                    let bytes=legacy_key(*logical,*scalar,*legacy_mods,term.modes(),*backtab,*keypad,fallback.as_deref().unwrap_or(text));
                    if !bytes.is_empty(){
                        done=shared.enqueue(&bytes,0);
                        if done&&owns_view{if term.display_offset()!=0{term.scroll(None);}visual=true;}
                    }
                }else if rc>0&&owns_view&&myterm_pane_modifier_only(*logical)==0{visual=true;}
            }
            FrontendEvent::Release{key,mods}=>{
                let owner=held_key(owners,*key);
                if owner!=0&&(owner as usize)<KeyBits::LIMIT{
                    done=release_locked(owners,&mut term,owner as usize,*mods);
                }
            }
            FrontendEvent::Focus{gained,count}=>{
                if !*gained{
                    for i in 1..KeyBits::LIMIT{
                        if !release_locked(owners,&mut term,i,0){done=false;break;}
                    }
                }
                if done{
                    done=term.focus_report(*gained);
                    if done&&*count>1{*count-=1;*gained=!*gained;done=false;accepted=false;}
                }
            }
            FrontendEvent::Raw{bytes,bottom,clear,view}=>{
                done=shared.enqueue(bytes,0);
                if done&&*view==current_view{if *bottom&&term.display_offset()!=0{term.scroll(None);visual=true;}visual|=*clear;}
            }
            FrontendEvent::Pointer{data,release,..}=>{
                if data.encode(&mut term){
                    done=shared.enqueue(&data.storage.bytes,if *release!=0{crate::RESPONSE_LIMIT}else{0});
                    if done&&data.view==current_view{if data.bottom{term.scroll(None);visual=true;}visual|=data.clear;}
                }else{
                    done=false;pointer_fault=data.failures==1;
                    retry=Some(Instant::now()+Duration::from_millis((50u64<<data.failures.saturating_sub(1).min(4)).min(1000)));
                }
            }
            FrontendEvent::ViewScroll{lines,view}=>{
                if *view==current_view {
                    let before=term.display_offset();let generation=term.selection_generation();term.scroll(Some(*lines));
                    let moved=before!=term.display_offset();
                    if moved{shared.frontend_view_scrolled.store(true,std::sync::atomic::Ordering::Release);}
                    if moved||generation!=term.selection_generation(){shared.signal_render();}
                }
            }
            FrontendEvent::PendingPaste{bytes:Some(bytes),view,expired,..}=>{
                if *expired{shared.frontend_rejected.store(true,std::sync::atomic::Ordering::Release);shared.signal_mailbox();}
                if !bytes.is_empty(){
                    if let Some(encoded)=paste_bytes(bytes,term.bracketed_paste()){
                        done=shared.enqueue_paste(encoded);
                        if done&&*view==current_view&&term.display_offset()!=0{term.scroll(None);visual=true;}
                    }else{shared.frontend_rejected.store(true,std::sync::atomic::Ordering::Release);shared.signal_mailbox();}
                }
            }
            FrontendEvent::PendingPaste{bytes:None,..}=>unreachable!("unresolved clipboard head cannot be taken"),
            FrontendEvent::Paste{bytes,view}=>{
                if let Some(encoded)=paste_bytes(bytes,term.bracketed_paste()){
                    done=shared.enqueue_paste(encoded);
                    if done&&*view==current_view&&term.display_offset()!=0{term.scroll(None);visual=true;}
                }else{shared.frontend_rejected.store(true,std::sync::atomic::Ordering::Release);shared.signal_mailbox();}
            }
        }
        if visual{term.selection_apply(SelectOp::Clear);shared.signal_render();}
        drop(term);
        let mut q=mutex(&shared.commands);
        q.frontend.finish(event,done);
        if let Some(at)=retry{q.frontend.retry_at=Some(at);}
        let no_byte_edge=!done&&accepted&&q.input.is_empty();
        let first_fault=no_byte_edge&&!q.frontend.blocked_empty;
        // A newer admission may have seen this head inflight before the
        // blocked flag was published. Its existing epoch is a real edge.
        let rearm=no_byte_edge&&q.input_epoch!=attempt_epoch;
        if no_byte_edge{q.frontend.blocked_empty=true;}
        drop(q);
        if rearm{shared.command.signal();}
        if first_fault||pointer_fault{
            shared.frontend_rejected.store(true,std::sync::atomic::Ordering::Release);
            shared.signal_mailbox();
        }
        if !done&&accepted{return;}
    }
    // More accepted work remains after a bounded successful batch. Rearm
    // only for that work; no idle timer or busy retry for backpressure.
    if !mutex(&shared.commands).frontend.is_empty(){shared.command.signal();}
}

#[cfg(test)]
mod ordered_frontend_tests {
    use super::*;
    fn key(action:u32)->FrontendEvent{FrontendEvent::Key{action,key:GHOSTTY_KEY_A,mods:0,consumed:0,base:97,text:b"a".to_vec(),protocol_valid:true,
        logical:GHOSTTY_KEY_A,scalar:97,legacy_mods:0,backtab:false,keypad:false,fallback:None,view:0}}
    #[test]
    fn frontend_preserves_reserved_release_and_focus_under_full_admission(){
        let mut q=FrontendQueue::default();
        assert!(q.submit(key(1),1,0));
        for _ in 0..FRONTEND_EVENTS-3{assert!(q.submit(key(2),0,0));}
        assert!(!q.submit(key(2),0,0));
        assert!(q.submit(FrontendEvent::Release{key:GHOSTTY_KEY_A,mods:0},0,1));
        assert!(q.focus(false,0));assert!(q.focus(true,0));
        assert!(!q.submit(key(1),1,0));
        for _ in 0..FRONTEND_EVENTS-2{assert!(matches!(q.take(),Some(FrontendEvent::Key{..})));q.finish(key(1),true);}
        let up=q.take().unwrap();assert!(matches!(up,FrontendEvent::Release{..}));q.finish(up,true);
        let f=q.take().unwrap();assert!(matches!(f,FrontendEvent::Focus{gained:false,count:2}));q.finish(f,true);
        assert!(q.is_empty()&&q.reserved==0&&q.bytes==0);
    }
    #[test]
    fn frontend_worker_exact_live_protocol_order_and_newer_selection(){
        use crate::{Shared,Size,ghostty::Backend,INPUT_LIMIT};
        use std::sync::{Arc,Mutex,atomic::Ordering};
        let size=Size::new(8,4).unwrap();
        let shared=Arc::new(Shared::new(size).unwrap());
        let mut session=MytermSession{
            terminal:Arc::new(Mutex::new(Backend::new(size,100,shared.clone()).unwrap())),
            shared:shared.clone(),worker:None,shell_pid:0,clipboard_pty_verified:false,close_identity:None,
        };
        let mut pane=MytermPaneUi::default();let mut owner=MytermPaneUi::default();
        let take=||mutex(&shared.commands).input.drain(..).collect::<Vec<u8>>();
        let empty=std::ptr::null();let raw=b"raw";let paste=b"paste";
        unsafe{
            // Queue under old modes; worker must encode against newer real model.
            assert_eq!(myterm_pane_post_key(&mut pane,&mut session,1,GHOSTTY_KEY_F1,0,0,0,empty,0,GHOSTTY_KEY_F1,0,0,0,0,empty,0,0),1);
            assert_eq!(myterm_pane_post_key(&mut pane,&mut session,2,GHOSTTY_KEY_F1,0,0,0,empty,0,GHOSTTY_KEY_F1,0,0,0,0,empty,0,0),1);
            assert_eq!(myterm_pane_post_raw(&mut session,raw.as_ptr(),raw.len(),1,1),1);
            assert_eq!(myterm_pane_post_paste(&mut session,paste.as_ptr(),paste.len()),1);
            assert_eq!(myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0),1);
            assert_eq!(myterm_pane_post_focus(&mut pane,&mut session,0),1);
            assert_eq!(myterm_pane_post_focus(&mut pane,&mut session,1),1);
        }
        {
            let mut term=mutex(&session.terminal);term.write(b"abc\x1b[>11u\x1b[?2004h\x1b[?1004h");
            // A newer explicit selection owns the view despite older queued input.
            shared.frontend_view_epoch.fetch_add(1,Ordering::Release);
            assert!(term.selection_apply(SelectOp::Start(0,0)));
            assert!(term.selection_apply(SelectOp::Extend(1,false)));
        }
        assert!(shared.enqueue(&vec![b'x';INPUT_LIMIT],0));
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert!(!mutex(&shared.commands).frontend.is_empty());
        assert_eq!(mutex(&shared.commands).key_release_reserved,0);
        assert_eq!(take(),vec![b'x';INPUT_LIMIT]);
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert_eq!(take(),b"\x1b[1;1:1P\x1b[1;1:2Praw\x1b[200~paste\x1b[201~\x1b[1;1:3P\x1b[O\x1b[I");
        assert!(mutex(&session.terminal).selection_exists());
        assert_eq!(mutex(&shared.commands).key_release_reserved,0);
        assert!(mutex(&shared.commands).frontend.is_empty());
        drain_frontend(&shared,&session.terminal,&mut owner);assert!(take().is_empty());
        unsafe{assert_eq!(myterm_pane_post_raw(&mut session,raw.as_ptr(),raw.len(),1,1),1);}
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert_eq!(take(),raw);assert!(!mutex(&session.terminal).selection_exists());
    }
    #[test]
    fn frontend_empty_byte_refusal_retains_exact_owner_and_new_edge_recovers(){
        use crate::{Shared,Size,ghostty::Backend,KEY_RELEASE_BYTES};
        use std::sync::{Arc,Mutex,atomic::Ordering};
        let size=Size::new(8,4).unwrap();let shared=Arc::new(Shared::new(size).unwrap());
        let mut session=MytermSession{terminal:Arc::new(Mutex::new(Backend::new(size,100,shared.clone()).unwrap())),
            shared:shared.clone(),worker:None,shell_pid:0,clipboard_pty_verified:false,close_identity:None};
        let mut pane=MytermPaneUi::default();let mut owner=MytermPaneUi::default();let empty=std::ptr::null();
        mutex(&session.terminal).write(b"\x1b[>11u");
        unsafe{assert_eq!(myterm_pane_post_key(&mut pane,&mut session,1,GHOSTTY_KEY_F1,0,0,0,empty,0,GHOSTTY_KEY_F1,0,0,0,0,empty,0,0),1);}
        drain_frontend(&shared,&session.terminal,&mut owner);
        {let mut q=mutex(&shared.commands);assert_eq!(q.input.drain(..).collect::<Vec<_>>(),b"\x1b[1;1:1P");
         assert_eq!(q.key_release_reserved,KEY_RELEASE_BYTES);q.key_release_reserved=0;}
        // Test-only invariant fault, no bytes to make PTY POLLOUT readiness possible.
        unsafe{assert_eq!(myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0),1);}
        shared.command.drain();drain_frontend(&shared,&session.terminal,&mut owner);
        assert!(owner.keys_reported.get(GHOSTTY_KEY_F1 as usize));
        assert!(mutex(&shared.commands).frontend.blocked_empty);
        assert!(shared.frontend_rejected.swap(false,Ordering::AcqRel));
        assert_eq!(shared.command.drain(),0,"failed empty head must not spin");
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert!(!shared.frontend_rejected.swap(false,Ordering::AcqRel),"one fault per head");
        // Restore the exact reservation, then a genuine new input event rearms.
        mutex(&shared.commands).key_release_reserved=KEY_RELEASE_BYTES;
        unsafe{assert_eq!(myterm_pane_post_raw(&mut session,b"x".as_ptr(),1,0,0),1);}
        assert!(shared.command.drain()>0);
        drain_frontend(&shared,&session.terminal,&mut owner);
        let mut q=mutex(&shared.commands);assert!(!q.frontend.blocked_empty&&q.frontend.is_empty());
        assert_eq!(q.input.drain(..).collect::<Vec<_>>(),b"\x1b[1;1:3Px");
        assert_eq!(q.key_release_reserved,0);assert!(!owner.keys_reported.get(GHOSTTY_KEY_F1 as usize));
    }
    #[test]
    fn frontend_empty_refusal_observes_concurrent_admission_epoch(){
        use crate::{Shared,Size,ghostty::Backend,KEY_RELEASE_BYTES};
        use std::{sync::{Arc,Mutex,atomic::Ordering},time::{Duration,Instant}};
        let size=Size::new(8,4).unwrap();let shared=Arc::new(Shared::new(size).unwrap());
        let mut session=MytermSession{terminal:Arc::new(Mutex::new(Backend::new(size,100,shared.clone()).unwrap())),
            shared:shared.clone(),worker:None,shell_pid:0,clipboard_pty_verified:false,close_identity:None};
        let mut pane=MytermPaneUi::default();let mut owner=MytermPaneUi::default();let empty=std::ptr::null();
        mutex(&session.terminal).write(b"\x1b[>11u");
        unsafe{assert_eq!(myterm_pane_post_key(&mut pane,&mut session,1,GHOSTTY_KEY_F1,0,0,0,empty,0,GHOSTTY_KEY_F1,0,0,0,0,empty,0,0),1);}
        drain_frontend(&shared,&session.terminal,&mut owner);
        {let mut q=mutex(&shared.commands);assert_eq!(q.input.drain(..).collect::<Vec<_>>(),b"\x1b[1;1:1P");assert_eq!(q.key_release_reserved,KEY_RELEASE_BYTES);q.key_release_reserved=0;}
        unsafe{assert_eq!(myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0),1);}
        shared.command.drain();
        let terminal=session.terminal.clone();let model=mutex(&terminal);
        std::thread::scope(|scope|{
            let worker=scope.spawn(||drain_frontend(&shared,&terminal,&mut owner));
            let deadline=Instant::now()+Duration::from_secs(2);
            while !mutex(&shared.commands).frontend.inflight{assert!(Instant::now()<deadline);std::thread::yield_now();}
            // This real new event sees the head inflight, before its empty
            // refusal can publish blocked_empty. No command edge yet.
            unsafe{assert_eq!(myterm_pane_post_raw(&mut session,b"x".as_ptr(),1,0,0),1);}
            assert_eq!(shared.command.drain(),0);
            drop(model);worker.join().unwrap();
        });
        assert!(shared.frontend_rejected.swap(false,Ordering::AcqRel));
        assert!(mutex(&shared.commands).frontend.blocked_empty);
        assert!(shared.command.drain()>0,"inflight newer epoch must rearm after empty refusal");
        assert!(owner.keys_reported.get(GHOSTTY_KEY_F1 as usize));
        mutex(&shared.commands).key_release_reserved=KEY_RELEASE_BYTES;
        drain_frontend(&shared,&session.terminal,&mut owner);
        let mut q=mutex(&shared.commands);assert!(q.frontend.is_empty()&&!q.frontend.blocked_empty);
        assert_eq!(q.input.drain(..).collect::<Vec<_>>(),b"\x1b[1;1:3Px");assert_eq!(q.key_release_reserved,0);
    }
    #[test]
    fn frontend_retry_stays_before_later_raw_and_paste(){
        let mut q=FrontendQueue::default();
        assert!(q.submit(key(1),1,0));let held=q.take().unwrap();
        assert!(q.submit(FrontendEvent::Raw{bytes:b"raw".to_vec(),bottom:true,clear:false,view:0},0,0));
        assert!(q.submit(FrontendEvent::Paste{bytes:b"paste".to_vec(),view:0},0,0));
        q.finish(held,false);let retry=q.take().unwrap();assert!(matches!(retry,FrontendEvent::Key{..}));q.finish(retry,true);
        let raw=q.take().unwrap();assert!(matches!(raw,FrontendEvent::Raw{..}));q.finish(raw,true);
        let paste=q.take().unwrap();assert!(matches!(paste,FrontendEvent::Paste{..}));q.finish(paste,true);
        assert!(q.submit(FrontendEvent::Release{key:GHOSTTY_KEY_A,mods:0},0,1));
        let up=q.take().unwrap();q.finish(up,true);
        assert!(q.is_empty()&&q.reserved==0&&q.bytes==0);
    }
    // Same actual RED oracles now exercise the corrected production path.
    // Keep the exact byte sequences and chronology assertions unchanged.
    fn mixed_frontend_session(modes:&[u8])->(std::sync::Arc<crate::Shared>,MytermSession){
        use crate::{Shared,Size,ghostty::Backend};
        use std::sync::{Arc,Mutex};
        let size=Size::new(80,24).unwrap();
        let shared=Arc::new(Shared::new(size).unwrap());
        let session=MytermSession{
            terminal:Arc::new(Mutex::new(Backend::new(size,100,shared.clone()).unwrap())),
            shared:shared.clone(),worker:None,shell_pid:0,clipboard_pty_verified:false,close_identity:None,
        };
        mutex(&session.terminal).write(modes);
        (shared,session)
    }
    fn mixed_frontend_down(pane:&mut MytermPaneUi,session:&mut MytermSession){
        let empty=std::ptr::null();
        assert_eq!(unsafe{myterm_pane_post_key(pane,session,1,GHOSTTY_KEY_F1,0,0,0,empty,0,
            GHOSTTY_KEY_F1,0,0,0,0,empty,0,0)},1);
    }
    #[test]
    fn frontend_accepted_key_immediately_retires_only_old_selection(){
        use std::sync::atomic::Ordering;
        let(shared,mut session)=mixed_frontend_session(b"abc");
        let mut pane=MytermPaneUi::default();let mut owner=MytermPaneUi::default();
        let empty=std::ptr::null();
        let select=|session:&MytermSession|{
            let mut t=mutex(&session.terminal);
            shared.frontend_view_epoch.fetch_add(1,Ordering::AcqRel);
            assert!(t.selection_apply(SelectOp::Start(0,0)));
            assert!(t.selection_apply(SelectOp::Extend(1,false)));
        };
        select(&session);
        let epoch=shared.frontend_view_epoch.load(Ordering::Acquire);
        let post=|pane:&mut MytermPaneUi,session:&mut MytermSession,key:u32,active:u32|unsafe{
            myterm_pane_post_key(pane,session,1,key,0,0,0,empty,0,key,0,0,0,0,empty,0,active)
        };
        assert_eq!(post(&mut pane,&mut session,GHOSTTY_KEY_SHIFT_LEFT,1),1);
        assert_eq!(shared.frontend_view_epoch.load(Ordering::Acquire),epoch);
        assert!(mutex(&session.terminal).selection_exists());
        mutex(&shared.commands).closed=true;
        assert_eq!(post(&mut pane,&mut session,GHOSTTY_KEY_ARROW_LEFT,1),0);
        mutex(&shared.commands).closed=false;
        assert_eq!(shared.frontend_view_epoch.load(Ordering::Acquire),epoch);
        assert!(mutex(&session.terminal).selection_exists());
        assert_eq!(post(&mut pane,&mut session,GHOSTTY_KEY_ARROW_LEFT,1),2);
        let accepted_epoch=shared.frontend_view_epoch.load(Ordering::Acquire);
        assert_eq!(accepted_epoch,epoch.wrapping_add(1));
        {
            let mut t=mutex(&session.terminal);
            assert!(!t.selection_exists());
            assert_eq!(t.selection_projection().visible,0);
            assert!(t.selection_copy().is_err());
        }
        assert_eq!(post(&mut pane,&mut session,GHOSTTY_KEY_ARROW_RIGHT,0),1);
        assert_eq!(shared.frontend_view_epoch.load(Ordering::Acquire),accepted_epoch);
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert!(!mutex(&session.terminal).selection_exists());
        assert_eq!(mutex(&shared.commands).input.drain(..).collect::<Vec<_>>(),b"\x1b[D\x1b[C");
        select(&session);
        assert_eq!(post(&mut pane,&mut session,GHOSTTY_KEY_ARROW_LEFT,1),2);
        select(&session); // A later genuine local owner supersedes the old wire.
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert!(mutex(&session.terminal).selection_exists());
        assert_eq!(mutex(&shared.commands).input.drain(..).collect::<Vec<_>>(),b"\x1b[D");
    }
    #[test]
    fn frontend_mixed_native_sgr_wire_order(){
        let(shared,mut session)=mixed_frontend_session(b"\x1b[>11u\x1b[?1000h\x1b[?1006h");
        let mut pane=MytermPaneUi::default();let mut owner=MytermPaneUi::default();
        mixed_frontend_down(&mut pane,&mut session);
        // The corrected Qt adapter dispatches this real combined plan/encode ABI.
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_PRESS,LEFT,LEFT,0),1);
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_RELEASE,LEFT,0,0),1);
        assert_eq!(unsafe{myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0)},1);
        drain_frontend(&shared,&session.terminal,&mut owner);
        let mut q=mutex(&shared.commands);
        assert!(q.frontend.is_empty());assert_eq!(q.key_release_reserved,0);
        assert_eq!(q.input.drain(..).collect::<Vec<_>>(),
            b"\x1b[1;1:1P\x1b[<0;2;2M\x1b[<0;2;2m\x1b[1;1:3P",
            "first accepted key must precede the later native mouse reports");
    }
    #[test]
    fn frontend_mixed_native_alternate_wheel_wire_order(){
        let(shared,mut session)=mixed_frontend_session(b"\x1b[?1049h\x1b[?1007h\x1b[>11u");
        let mut pane=MytermPaneUi::default();let mut owner=MytermPaneUi::default();
        mixed_frontend_down(&mut pane,&mut session);
        let mut event=MytermPaneMouseEvent{kind:MOUSE_WHEEL,cols:80,rows:24,cell_w:8,cell_h:16,
            angle_y:120,..Default::default()};
        {
            let t=mutex(&session.terminal);
            assert!(t.alternate_scroll_enabled());
            event.generation=t.selection_generation();event.mode=t.modes();
        }
        let mut plan=MytermPaneMousePlan::default();
        let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&event,&mut plan,
            reports.as_mut_ptr().cast(),64)},1);
        assert_eq!((plan.scroll,plan.reports),(0,0));
        assert_eq!(unsafe{myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0)},1);
        drain_frontend(&shared,&session.terminal,&mut owner);
        let mut q=mutex(&shared.commands);
        assert!(q.frontend.is_empty());assert_eq!(q.key_release_reserved,0);
        assert_eq!(q.input.drain(..).collect::<Vec<_>>(),
            b"\x1b[1;1:1P\x1b[A\x1b[A\x1b[A\x1b[1;1:3P",
            "first accepted key must precede the later actual DEC wheel arrows");
    }

    fn pointer(pane:&mut MytermPaneUi,session:&mut MytermSession,kind:u32,button:u32,buttons:u32,angle_y:i32)->i32{
        let mut e=MytermPaneMouseEvent{kind,button,buttons,cols:80,rows:24,cell_w:8,cell_h:16,x:8.,y:16.,angle_y,..Default::default()};
        {let t=mutex(&session.terminal);e.generation=t.selection_generation();e.mode=t.modes();}
        let mut plan=MytermPaneMousePlan::default();let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        unsafe{myterm_pane_mouse(pane,session,&e,&mut plan,reports.as_mut_ptr().cast(),64)}
    }
    #[test]
    fn frontend_pointer_release_reservation_survives_budget_and_focus(){
        let(shared,mut session)=mixed_frontend_session(b"\x1b[?1000h\x1b[?1006h");
        let mut pane=MytermPaneUi::default();let mut owner=MytermPaneUi::default();
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_PRESS,LEFT,LEFT,0),1);
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_PRESS,RIGHT,LEFT|RIGHT,0),1);
        {let q=mutex(&shared.commands);assert_eq!(q.frontend.pointer_reserved,256);assert_eq!(q.frontend.reserved,2);}
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_WHEEL,0,LEFT|RIGHT,120),1);
        assert_eq!(mutex(&shared.commands).frontend.pointer_reserved,256);
        let occupied=mutex(&shared.commands).frontend.bytes;
        let filler=vec![b'x';crate::INPUT_LIMIT-occupied-256];
        assert_eq!(unsafe{myterm_pane_post_raw(&mut session,filler.as_ptr(),filler.len(),0,0)},1);
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_PRESS,MIDDLE,LEFT|RIGHT|MIDDLE,0),2);
        assert_eq!(pane.app_buttons,LEFT|RIGHT);
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_FINISH,0,0,0),1);
        assert_eq!(pane.app_buttons,0);
        assert_eq!(mutex(&shared.commands).frontend.pointer_reserved,0);
        drain_frontend(&shared,&session.terminal,&mut owner);
        let mut q=mutex(&shared.commands);
        let bytes=q.input.drain(..).collect::<Vec<_>>();
        assert!(q.frontend.is_empty());assert_eq!(q.frontend.reserved,0);
        assert!(bytes.starts_with(b"\x1b[<0;2;2M\x1b[<2;2;2M"));
        assert!(bytes.ends_with(b"\x1b[<0;2;2m\x1b[<2;2;2m"));
    }
    #[test]
    fn frontend_unowned_stale_presented_mode_does_not_drop_or_claim_press(){
        let(shared,mut session)=mixed_frontend_session(b"");
        let mut pane=MytermPaneUi::default();
        let mut e=MytermPaneMouseEvent{kind:MOUSE_PRESS,button:LEFT,buttons:LEFT,cols:80,rows:24,cell_w:8,cell_h:16,x:8.,y:16.,..Default::default()};
        {let t=mutex(&session.terminal);e.mode=t.modes();e.generation=t.selection_generation();}
        let model=session.terminal.clone();let mut held=mutex(&model);held.write(b"\x1b[?1000h\x1b[?1006h");
        let mut plan=MytermPaneMousePlan::default();let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},-1);
        assert_eq!(pane.app_buttons|pane.local_buttons,0);assert!(mutex(&shared.commands).frontend.is_empty());
        e.mode=held.modes();e.generation=held.selection_generation();
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
        assert_eq!(pane.app_buttons,LEFT);drop(held);
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_RELEASE,LEFT,0,0),1);
        drain_frontend(&shared,&session.terminal,&mut MytermPaneUi::default());
        assert_eq!(mutex(&shared.commands).input.drain(..).collect::<Vec<_>>(),b"\x1b[<0;2;2M\x1b[<0;2;2m");
    }
    #[test]
    fn frontend_pointer_held_model_admits_and_failed_release_keeps_fifo_head(){
        let(shared,mut session)=mixed_frontend_session(b"\x1b[?1000h\x1b[?1006h");
        let mut pane=MytermPaneUi::default();let mut owner=MytermPaneUi::default();
        let mut e=MytermPaneMouseEvent{kind:MOUSE_PRESS,button:LEFT,buttons:LEFT,cols:80,rows:24,cell_w:8,cell_h:16,x:8.,y:16.,..Default::default()};
        {let t=mutex(&session.terminal);e.mode=t.modes();e.generation=t.selection_generation();}
        let model=session.terminal.clone();let held=mutex(&model);
        let mut plan=MytermPaneMousePlan::default();let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
        drop(held);drain_frontend(&shared,&session.terminal,&mut owner);
        assert_eq!(mutex(&shared.commands).input.drain(..).collect::<Vec<_>>(),b"\x1b[<0;2;2M");
        let held=mutex(&model);
        e.kind=MOUSE_FINISH;e.button=0;e.buttons=0;e.cols=0;e.rows=0;e.mode=0;
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
        assert_eq!(pane.app_buttons,0);drop(pane);drop(held);
        let raw=b"later";assert_eq!(unsafe{myterm_pane_post_raw(&mut session,raw.as_ptr(),raw.len(),0,0)},1);
        mutex(&session.terminal).fail_next_pointer_encoding();
        drain_frontend(&shared,&session.terminal,&mut owner);
        {let q=mutex(&shared.commands);assert!(q.input.is_empty()&&q.frontend.retry_delay_ms().is_some());}
        std::thread::sleep(Duration::from_millis(65));
        drain_frontend(&shared,&session.terminal,&mut owner);
        let mut q=mutex(&shared.commands);assert!(q.frontend.is_empty());
        assert_eq!(q.input.drain(..).collect::<Vec<_>>(),b"\x1b[<0;2;2mlater");
    }
    #[test]
    fn frontend_owned_release_preserves_press_contract_across_live_mode_switch(){
        let(shared,mut session)=mixed_frontend_session(b"\x1b[?1000h\x1b[?1006h");
        let(mut pane,mut owner)=(MytermPaneUi::default(),MytermPaneUi::default());
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_PRESS,LEFT,LEFT,0),1);
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert_eq!(mutex(&shared.commands).input.drain(..).collect::<Vec<_>>(),b"\x1b[<0;2;2M");
        mutex(&session.terminal).write(b"\x1b[?1000l\x1b[?1006l\x1b[?1015h");
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_RELEASE,LEFT,0,0),1);
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert_eq!(mutex(&shared.commands).input.drain(..).collect::<Vec<_>>(),b"\x1b[<0;2;2m");
        assert_eq!(pane.app_buttons,0);
    }
    #[test]
    fn frontend_clipboard_reservation_keeps_snapshot_before_later_key(){
        let(shared,mut session)=mixed_frontend_session(b"\x1b[>11u");
        let(mut pane,mut owner)=(MytermPaneUi::default(),MytermPaneUi::default());
        let token=unsafe{myterm_pane_reserve_paste(&mut session)};assert_ne!(token,0);
        mixed_frontend_down(&mut pane,&mut session);
        assert_eq!(unsafe{myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0)},1);
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert!(mutex(&shared.commands).input.is_empty());
        let mut original=b"original".to_vec();
        assert_eq!(unsafe{myterm_pane_resolve_paste(&mut session,token,original.as_ptr(),original.len())},1);
        original.fill(b'x');
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert_eq!(mutex(&shared.commands).input.drain(..).collect::<Vec<_>>(),b"original\x1b[1;1:1P\x1b[1;1:3P");
    }
    #[test]
    fn frontend_explicit_clipboard_cancel_releases_ordered_head_immediately(){
        let(shared,mut session)=mixed_frontend_session(b"\x1b[>11u");
        let(mut pane,mut owner)=(MytermPaneUi::default(),MytermPaneUi::default());
        let token=unsafe{myterm_pane_reserve_paste(&mut session)};assert_ne!(token,0);
        mixed_frontend_down(&mut pane,&mut session);
        assert_eq!(unsafe{myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0)},1);
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert!(mutex(&shared.commands).input.is_empty());
        assert_eq!(unsafe{myterm_pane_resolve_paste(&mut session,token,std::ptr::null(),0)},1);
        let stale=b"STALE";assert_eq!(unsafe{myterm_pane_resolve_paste(&mut session,token,stale.as_ptr(),stale.len())},-1);
        drain_frontend(&shared,&session.terminal,&mut owner);
        {let mut q=mutex(&shared.commands);assert!(q.frontend.is_empty());
         assert_eq!(q.input.drain(..).collect::<Vec<_>>(),b"\x1b[1;1:1P\x1b[1;1:3P");}
        let next=unsafe{myterm_pane_reserve_paste(&mut session)};assert_ne!(next,0);assert_ne!(next,token);
        assert_eq!(unsafe{myterm_pane_resolve_paste(&mut session,token,std::ptr::null(),0)},-1);
        let fresh=b"fresh";assert_eq!(unsafe{myterm_pane_resolve_paste(&mut session,next,fresh.as_ptr(),fresh.len())},1);
        mixed_frontend_down(&mut pane,&mut session);
        assert_eq!(unsafe{myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0)},1);
        drain_frontend(&shared,&session.terminal,&mut owner);
        let mut q=mutex(&shared.commands);assert!(q.frontend.is_empty());
        assert_eq!(q.input.drain(..).collect::<Vec<_>>(),b"fresh\x1b[1;1:1P\x1b[1;1:3P");
    }
    #[test]
    fn frontend_unresolved_clipboard_timeout_releases_ordered_head(){
        let(shared,mut session)=mixed_frontend_session(b"\x1b[>11u");
        let(mut pane,mut owner)=(MytermPaneUi::default(),MytermPaneUi::default());
        let token=unsafe{myterm_pane_reserve_paste(&mut session)};assert_ne!(token,0);
        mixed_frontend_down(&mut pane,&mut session);
        assert_eq!(unsafe{myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0)},1);
        {let mut q=mutex(&shared.commands);assert!(q.frontend.retry_delay_ms().is_some());
         if let Some(FrontendEvent::PendingPaste{deadline,..})=q.frontend.pending.front_mut(){*deadline=Instant::now();}else{panic!("expected unresolved head");}}
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert_eq!(mutex(&shared.commands).input.drain(..).collect::<Vec<_>>(),b"\x1b[1;1:1P\x1b[1;1:3P");
        let late=b"wrong";assert_eq!(unsafe{myterm_pane_resolve_paste(&mut session,token,late.as_ptr(),late.len())},-1);
    }
    #[test]
    fn frontend_new_app_gesture_after_deferred_local_wheel_keeps_wire_order(){
        let(shared,mut session)=mixed_frontend_session(b"");
        let(mut pane,mut owner)=(MytermPaneUi::default(),MytermPaneUi::default());
        let model=session.terminal.clone();let mut held=mutex(&model);
        let mut e=MytermPaneMouseEvent{kind:MOUSE_WHEEL,cols:80,rows:24,cell_w:8,cell_h:16,angle_y:120,..Default::default()};
        e.generation=held.selection_generation();
        let mut plan=MytermPaneMousePlan::default();let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
        assert_eq!(plan.scroll,3);
        let mut zoom=e;zoom.mods=CTRL;
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&zoom,&mut plan,reports.as_mut_ptr().cast(),64)},4);
        assert_eq!(plan.zoom,1);zoom.mode=DEFERRED_LOCAL|PREPLANNED_ZOOM;zoom.angle_y=plan.zoom;
        held.write(b"\x1b[>11u\x1b[?1000h\x1b[?1006h");
        assert_ne!(unsafe{myterm_pane_pointer_route(&pane,&session,MOUSE_PRESS,0)}&DEFERRED_LOCAL,0);
        e.mode=held.modes();e.kind=MOUSE_PRESS;e.button=LEFT;e.buttons=LEFT;e.x=8.;e.y=16.;e.angle_y=0;e.generation=held.selection_generation();
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
        mixed_frontend_down(&mut pane,&mut session);
        e.kind=MOUSE_RELEASE;e.buttons=0;
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
        assert_eq!(unsafe{myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0)},1);
        drop(held);drain_frontend(&shared,&session.terminal,&mut owner);
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&zoom,&mut plan,reports.as_mut_ptr().cast(),64)},1);assert_eq!(plan.zoom,1);
        assert_eq!(mutex(&shared.commands).input.drain(..).collect::<Vec<_>>(),b"\x1b[<0;2;2M\x1b[1;1:1P\x1b[<0;2;2m\x1b[1;1:3P");
    }
    #[test]
    fn frontend_new_alternate_wheel_after_deferred_local_wheel_keeps_wire_order(){
        let(shared,mut session)=mixed_frontend_session(b"");
        let(mut pane,mut owner)=(MytermPaneUi::default(),MytermPaneUi::default());
        let model=session.terminal.clone();let mut held=mutex(&model);
        let mut e=MytermPaneMouseEvent{kind:MOUSE_WHEEL,cols:80,rows:24,cell_w:8,cell_h:16,angle_y:120,..Default::default()};
        e.generation=held.selection_generation();
        let mut plan=MytermPaneMousePlan::default();let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
        assert_eq!(plan.scroll,3);
        let mut zoom=e;zoom.mods=CTRL;
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&zoom,&mut plan,reports.as_mut_ptr().cast(),64)},4);
        assert_eq!(plan.zoom,1);zoom.mode=DEFERRED_LOCAL|PREPLANNED_ZOOM;zoom.angle_y=plan.zoom;
        held.write(b"\x1b[>11u");
        assert_eq!(held.kitty_keyboard(),11,"primary screen initial Kitty negotiation");
        held.write(b"\x1b[?1049h\x1b[?1007h");
        assert_eq!(held.kitty_keyboard(),0,"new alternate screen has its own Kitty stack");
        held.write(b"\x1b[>11u");
        assert_eq!(held.kitty_keyboard(),11,"negotiate on active alternate screen before F1");
        assert_ne!(unsafe{myterm_pane_pointer_route(&pane,&session,MOUSE_WHEEL,0)}&DEFERRED_LOCAL,0);
        assert_eq!(unsafe{myterm_pane_pointer_route(&pane,&session,MOUSE_PRESS,0)}&DEFERRED_LOCAL,0);
        assert_eq!(unsafe{myterm_pane_pointer_route(&pane,&session,MOUSE_WHEEL,CTRL)}&DEFERRED_LOCAL,0);
        assert_eq!(unsafe{myterm_pane_pointer_route(&pane,&session,MOUSE_WHEEL,CTRL|SHIFT)}&DEFERRED_LOCAL,0);
        e.mode=held.modes();e.generation=held.selection_generation();
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
        mixed_frontend_down(&mut pane,&mut session);
        assert_eq!(unsafe{myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0)},1);
        drop(held);
        assert_eq!(mutex(&session.terminal).kitty_keyboard(),11,"same active flags when worker encodes");
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&zoom,&mut plan,reports.as_mut_ptr().cast(),64)},1);assert_eq!(plan.zoom,1);
        let mut q=mutex(&shared.commands);assert_eq!(q.key_release_reserved,0);
        assert_eq!(q.input.drain(..).collect::<Vec<_>>(),b"\x1b[A\x1b[A\x1b[A\x1b[1;1:1P\x1b[1;1:3P");
    }
    #[test]
    fn frontend_deferred_local_never_becomes_app_bytes_after_later_key(){
        let(shared,mut session)=mixed_frontend_session(b"");
        let(mut pane,mut owner)=(MytermPaneUi::default(),MytermPaneUi::default());
        let mut e=MytermPaneMouseEvent{kind:MOUSE_PRESS,button:LEFT,buttons:LEFT,cols:80,rows:24,cell_w:8,cell_h:16,x:8.,y:16.,..Default::default()};
        {let t=mutex(&session.terminal);e.mode=t.modes();e.generation=t.selection_generation();}
        let model=session.terminal.clone();let mut held=mutex(&model);
        let mut plan=MytermPaneMousePlan::default();let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},3);
        held.write(b"\x1b[>11u\x1b[?1000h\x1b[?1006h");e.generation=held.selection_generation();
        mixed_frontend_down(&mut pane,&mut session);drop(held);
        e.mode=DEFERRED_LOCAL;
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
        assert_eq!(pane.app_buttons,0);assert_eq!(pane.local_buttons,LEFT);
        e.kind=MOUSE_RELEASE;e.buttons=0;
        assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
        assert_eq!(unsafe{myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0)},1);
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert_eq!(mutex(&shared.commands).input.drain(..).collect::<Vec<_>>(),b"\x1b[1;1:1P\x1b[1;1:3P");
    }
    // Diagnostic exact active-cell and view-epoch control. No production changes.
    fn deferred_viewport_order_case(order:u32)->(u64,u32){
        let(shared,mut session)=mixed_frontend_session(b"\x1b[>11u");
        let(mut pane,mut owner)=(MytermPaneUi::default(),MytermPaneUi::default());
        let model=session.terminal.clone();
        let mut e=MytermPaneMouseEvent{kind:MOUSE_WHEEL,cols:80,rows:24,cell_w:8,cell_h:16,angle_y:120,..Default::default()};
        {
            let mut t=mutex(&model);
            for _ in 0..90{t.write(b"history\r\n");}
            t.write(b"\x1b[1;5H\x1b[48;2;161;91;173m    \x1b[0m");
            assert_eq!(t.display_offset(),0);e.mode=t.modes();e.generation=t.selection_generation();
        }
        let mut cells=vec![crate::MytermCell::default();80*24];let mut snap=crate::MytermSnapshot::default();
        assert_eq!(unsafe{crate::myterm_snapshot(&mut session,cells.as_mut_ptr(),cells.len(),&mut snap)},80*24);
        assert_eq!((snap.cols,snap.rows),(80,24));
        assert_ne!(snap.generation,0);assert_eq!(snap.generation,mutex(&model).selection_generation());
        assert_eq!(cells[4].bg,0xa15bad);assert_eq!(snap.display_offset,0);
        let mut plan=MytermPaneMousePlan::default();let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        let mut zoom=e;zoom.mods=CTRL;
        if order==0 {
            assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
            assert_eq!(plan.scroll,3);assert_ne!(plan.refresh_required,MOUSE_REFRESH_QUEUED_SCROLL);assert_eq!(mutex(&model).display_offset(),3);
        } else if order>=2 {
            let held=mutex(&model);
            assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
            assert_eq!(plan.scroll,3);assert_eq!(plan.refresh_required,MOUSE_REFRESH_QUEUED_SCROLL);assert_eq!(held.display_offset(),0);
            assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&zoom,&mut plan,reports.as_mut_ptr().cast(),64)},4);
            assert_eq!(plan.zoom,1);zoom.mode=DEFERRED_LOCAL|PREPLANNED_ZOOM;zoom.angle_y=plan.zoom;
            mixed_frontend_down(&mut pane,&mut session);
            assert_eq!(unsafe{myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0)},1);
            drop(held);
        }
        if order<2 {
            mixed_frontend_down(&mut pane,&mut session);
            assert_eq!(unsafe{myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0)},1);
        }
        if order!=3 {
            drain_frontend(&shared,&session.terminal,&mut owner);
            assert_eq!(mutex(&model).display_offset(),0);
        }
        if order==1 {
            {let t=mutex(&model);e.generation=t.selection_generation();e.mode=t.modes();}
            assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
            assert_eq!(plan.scroll,3);
        }else if order>=2{
            assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&zoom,&mut plan,reports.as_mut_ptr().cast(),64)},1);
            assert_eq!(plan.zoom,1);
        }
        if order==3{drain_frontend(&shared,&session.terminal,&mut owner);}
        assert_eq!(mutex(&shared.commands).input.drain(..).collect::<Vec<_>>(),b"\x1b[1;1:1P\x1b[1;1:3P");
        cells.fill(crate::MytermCell::default());snap=crate::MytermSnapshot::default();
        assert_eq!(unsafe{crate::myterm_snapshot(&mut session,cells.as_mut_ptr(),cells.len(),&mut snap)},80*24);
        assert_eq!((snap.cols,snap.rows),(80,24));
        assert_ne!(snap.generation,0);assert_eq!(snap.generation,mutex(&model).selection_generation());
        let offset=mutex(&model).display_offset();assert_eq!(offset,u64::from(snap.display_offset));
        eprintln!("VIEWPORT_CAUSAL order={order} offset={offset} marker_bg={:06x}",cells[4].bg);
        (offset,cells[4].bg)
    }
    #[test]
    fn frontend_direct_wheel_then_key_follows_active_cell_control(){
        assert_eq!(deferred_viewport_order_case(0),(0,0xa15bad));
    }
    #[test]
    fn frontend_key_then_new_wheel_preserves_scrollback_control(){
        let(offset,bg)=deferred_viewport_order_case(1);assert_eq!(offset,3);assert_ne!(bg,0xa15bad);
    }
    #[test]
    fn frontend_deferred_older_wheel_after_worker_key_follows_active_cell(){
        assert_eq!(deferred_viewport_order_case(2),(0,0xa15bad));
    }
    #[test]
    fn frontend_deferred_older_wheel_before_worker_key_follows_active_cell(){
        assert_eq!(deferred_viewport_order_case(3),(0,0xa15bad));
    }
    #[test]
    fn frontend_ordered_pure_wheel_key_later_wheel_keeps_only_new_scrollback(){
        let(shared,mut session)=mixed_frontend_session(b"\x1b[>11u");
        let(mut pane,mut owner)=(MytermPaneUi::default(),MytermPaneUi::default());
        let model=session.terminal.clone();let mut held=mutex(&model);
        for _ in 0..90{held.write(b"history\r\n");}
        let mut e=MytermPaneMouseEvent{kind:MOUSE_WHEEL,cols:80,rows:24,cell_w:8,cell_h:16,angle_y:60,generation:held.selection_generation(),mode:held.modes(),..Default::default()};
        let mut plan=MytermPaneMousePlan::default();let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        for expected in [0,3]{
            assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);assert_eq!(plan.scroll,expected);
            assert_eq!(plan.refresh_required,if expected==0{0}else{MOUSE_REFRESH_QUEUED_SCROLL});
        }
        mixed_frontend_down(&mut pane,&mut session);
        assert_eq!(unsafe{myterm_pane_post_release(&mut pane,&mut session,GHOSTTY_KEY_F1,0)},1);
        e.angle_y=120;assert_eq!(unsafe{myterm_pane_mouse(&mut pane,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);assert_eq!(plan.scroll,3);
        assert_eq!(held.display_offset(),0);drop(held);drain_frontend(&shared,&session.terminal,&mut owner);
        assert_eq!(mutex(&model).display_offset(),3);
        assert_eq!(mutex(&shared.commands).input.drain(..).collect::<Vec<_>>(),b"\x1b[1;1:1P\x1b[1;1:3P");
        assert_eq!(unsafe{crate::myterm_take_frontend_view_scrolled(&mut session)},1);
        assert_eq!(unsafe{crate::myterm_take_frontend_view_scrolled(&mut session)},0);
    }
    #[test]
    fn frontend_frozen_zoom_after_selection_finish_retries_without_consuming_fraction(){
        let(shared,mut session)=mixed_frontend_session(b"hello selection");
        let mut pane=MytermPaneUi::default();let model=session.terminal.clone();
        let mut cells=vec![crate::MytermCell::default();80*24];let mut snap=crate::MytermSnapshot::default();
        assert_eq!(unsafe{crate::myterm_snapshot(&mut session,cells.as_mut_ptr(),cells.len(),&mut snap)},80*24);
        assert_eq!((snap.cols,snap.rows),(80,24));assert_ne!(snap.generation,0);
        assert_eq!(snap.generation,mutex(&model).selection_generation());
        let mut e=MytermPaneMouseEvent{kind:MOUSE_PRESS,button:LEFT,buttons:LEFT,cols:80,rows:24,cell_w:8,cell_h:16,x:8.,y:16.,generation:snap.generation,mode:snap.mode,..Default::default()};
        let mut plan=MytermPaneMousePlan::default();let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        let send=|p:&mut MytermPaneUi,s:&mut MytermSession,e:&MytermPaneMouseEvent,plan:&mut MytermPaneMousePlan,reports:&mut [MaybeUninit<MytermPaneMouseReport>;64]|unsafe{
            myterm_pane_mouse(p,s,e,plan,reports.as_mut_ptr().cast(),64)
        };
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),1);
        assert_eq!(pane.local_buttons,LEFT);assert!(pane.pending_select.is_some());
        let held=mutex(&model);
        e.kind=MOUSE_WHEEL;e.button=0;e.mods=CTRL;e.angle_y=60;
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),3);
        let mut finish=e;finish.kind=MOUSE_FINISH;finish.mods=0;finish.angle_y=0;finish.buttons=0;
        assert_eq!(send(&mut pane,&mut session,&finish,&mut plan,&mut reports),1);
        assert_eq!(pane.local_buttons,0);assert!(pane.pending_select.is_none());assert!(!pane.dragging);
        let before=(pane.wheel_angle,pane.wheel_pixel,pane.wheel_zoom,pane.wheel_precise);
        e.mode=DEFERRED_LOCAL;e.buttons=0;
        for _ in 0..2{
            assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),3);
            assert_eq!((pane.wheel_angle,pane.wheel_pixel,pane.wheel_zoom,pane.wheel_precise),before);
        }
        assert!(mutex(&shared.commands).frontend.is_empty());drop(held);
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),1);
        assert_eq!((plan.zoom,pane.wheel_angle.1),(0,60));
        e.mode=0;
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),1);
        assert_eq!((plan.zoom,pane.wheel_angle.1),(1,0));
        assert!(mutex(&shared.commands).frontend.is_empty());assert!(mutex(&shared.commands).input.is_empty());
    }
    #[test]
    fn frontend_pointer_contract_matches_actual_ghostty_formats(){
        for mode in [b"\x1b[?9h".as_slice(),b"\x1b[?1000h",b"\x1b[?1002h\x1b[?1005h",b"\x1b[?1003h\x1b[?1006h",b"\x1b[?1003h\x1b[?1015h",b"\x1b[?1003h\x1b[?1016h"]{
            let(shared,mut session)=mixed_frontend_session(mode);let(mut pane,mut owner)=(MytermPaneUi::default(),MytermPaneUi::default());
            let(reference,mut direct)=mixed_frontend_session(mode);
            assert_eq!(pointer(&mut pane,&mut session,MOUSE_PRESS,LEFT,LEFT,0),1);
            assert_eq!(pointer(&mut pane,&mut session,MOUSE_MOVE,0,LEFT,0),1);
            assert_eq!(pointer(&mut pane,&mut session,MOUSE_RELEASE,LEFT,0,0),1);
            for (action,pressed) in [(0,true),(2,true),(1,false)]{
                assert!(unsafe{crate::myterm_mouse(&mut direct,action,1,0,pressed,8.,16.,8,16)}>=0);
            }
            drain_frontend(&shared,&session.terminal,&mut owner);
            let actual=mutex(&shared.commands).input.drain(..).collect::<Vec<_>>();
            let expected=mutex(&reference.commands).input.drain(..).collect::<Vec<_>>();
            assert_eq!(actual,expected,"admitted mode mismatch {mode:?}");
        }
    }
    #[test]
    fn frontend_pointer_missing_physical_release_uses_only_owner_credit(){
        let(shared,mut session)=mixed_frontend_session(b"\x1b[?1003h\x1b[?1006h");
        let mut pane=MytermPaneUi::default();let mut owner=MytermPaneUi::default();
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_PRESS,LEFT,LEFT,0),1);
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_PRESS,RIGHT,LEFT|RIGHT,0),1);
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_MOVE,0,RIGHT,0),1);
        assert_eq!(pane.app_buttons,RIGHT);assert_eq!(mutex(&shared.commands).frontend.pointer_reserved,128);
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_RELEASE,RIGHT,0,0),1);
        drain_frontend(&shared,&session.terminal,&mut owner);
        let mut q=mutex(&shared.commands);assert!(q.frontend.is_empty());
        assert_eq!(q.frontend.pointer_reserved,0);assert_eq!(q.frontend.reserved,0);
        assert_eq!(q.input.drain(..).collect::<Vec<_>>(),b"\x1b[<0;2;2M\x1b[<2;2;2M\x1b[<0;2;2m\x1b[<2;2;2m");
    }
    #[test]
    fn frontend_pointer_retry_never_reencodes_after_live_mode_change(){
        let(shared,mut session)=mixed_frontend_session(b"\x1b[?1000h\x1b[?1006h");
        let mut pane=MytermPaneUi::default();let mut owner=MytermPaneUi::default();
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_PRESS,LEFT,LEFT,0),1);
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_RELEASE,LEFT,0,0),1);
        assert!(shared.enqueue(&vec![b'x';crate::INPUT_LIMIT],0));
        drain_frontend(&shared,&session.terminal,&mut owner);
        assert!(!mutex(&shared.commands).frontend.is_empty());
        mutex(&session.terminal).write(b"\x1b[?1000l\x1b[?1006l");
        mutex(&shared.commands).input.clear();
        drain_frontend(&shared,&session.terminal,&mut owner);
        let mut q=mutex(&shared.commands);assert!(q.frontend.is_empty());
        assert_eq!(q.input.drain(..).collect::<Vec<_>>(),b"\x1b[<0;2;2M\x1b[<0;2;2m");
    }
    #[test]
    fn frontend_pointer_focus_cancel_does_not_clear_newer_arm(){
        let(shared,mut session)=mixed_frontend_session(b"");
        let mut pane=MytermPaneUi::default();
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_PRESS,LEFT,LEFT,0),1);
        let original=pane.pending_arm_epoch.unwrap();
        let mut next=MytermPaneUi::default();
        assert_eq!(pointer(&mut next,&mut session,MOUSE_PRESS,LEFT,LEFT,0),1);
        assert_ne!(original,next.pending_arm_epoch.unwrap());
        assert_eq!(pointer(&mut pane,&mut session,MOUSE_FINISH,0,0,0),1);
        drain_frontend(&shared,&session.terminal,&mut MytermPaneUi::default());
        assert!(next.pending_select.is_some());
        assert_eq!(shared.frontend_view_epoch.load(std::sync::atomic::Ordering::Acquire),next.pending_arm_epoch.unwrap());
        // The real newer arm can still begin its drag after stale focus-out.
        let mut e=MytermPaneMouseEvent{kind:MOUSE_MOVE,buttons:LEFT,cols:80,rows:24,cell_w:8,cell_h:16,x:32.,y:16.,drag_distance:2,..Default::default()};
        {let t=mutex(&session.terminal);e.generation=t.selection_generation();e.mode=t.modes();}
        let mut plan=MytermPaneMousePlan::default();let mut reports=[MaybeUninit::<MytermPaneMouseReport>::uninit();64];
        assert_eq!(unsafe{myterm_pane_mouse(&mut next,&mut session,&e,&mut plan,reports.as_mut_ptr().cast(),64)},1);
        assert!(next.dragging);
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
    fn hide_selection_clear_is_immediate_under_model_lock_and_retires_without_wire() {
        use std::sync::{Arc,Mutex,atomic::Ordering};
        let size=crate::Size::new(8,4).unwrap();let shared=Arc::new(crate::Shared::new(size).unwrap());
        let mut session=MytermSession{terminal:Arc::new(Mutex::new(crate::ghostty::Backend::new(size,100,shared.clone()).unwrap())),
            shared:shared.clone(),worker:None,shell_pid:123,clipboard_pty_verified:false,close_identity:None};
        let mut pane=MytermPaneUi::default();let mut worker=MytermPaneUi::default();
        let terminal=session.terminal.clone();let mut held=mutex(&terminal);
        held.write(b"abcdef");assert!(held.selection_apply(SelectOp::Start(0,0)));assert!(held.selection_apply(SelectOp::Extend(1,false)));
        assert!(held.selection_exists());
        let epoch=shared.frontend_view_epoch.load(Ordering::Acquire);
        unsafe{myterm_pane_selection_clear_deferred(&mut pane,&mut session)};
        assert_ne!(shared.frontend_view_epoch.load(Ordering::Acquire),epoch);
        assert!(!held.selection_exists());assert!(shared.frontend_pointer_clear.load(Ordering::Acquire));
        drop(held);drain_frontend(&shared,&terminal,&mut worker);
        assert!(!shared.frontend_pointer_clear.load(Ordering::Acquire));assert!(!mutex(&terminal).selection_exists());
        assert!(mutex(&shared.commands).input.is_empty());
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
        assert_eq!((pane.local_buttons,pane.app_buttons,plan.reports,plan.projection_valid,plan.selection.active),(0,LEFT,1,SELECTION_PROJECTION_CLEAR,0));
        // No worker has run: a real snapshot and copy cannot resurrect the
        // old range. Explicit scroll changes the view epoch but owns no selection.
        assert!(shared.frontend_pointer_clear.load(std::sync::atomic::Ordering::Acquire));
        let stale=snapshot(&session);
        assert_eq!((stale.selection_state,stale.selection_visible,stale.selection_first,stale.selection_last),(0,0,0,0));
        let mut copied=MytermOwnedBytes::default();
        assert_eq!(unsafe{myterm_pane_copy(&mut session,&mut copied)},0);
        unsafe{crate::myterm_scroll_bottom(&mut session);}
        assert!(shared.frontend_pointer_clear.load(std::sync::atomic::Ordering::Acquire));
        let report=unsafe{reports[0].assume_init()};
        assert_eq!((report.action,report.button,report.pressed),(0,1,1));
        // Actual live-mode encoder and ordered worker, synthetic queue.
        let mut worker_owner=MytermPaneUi::default();
        drain_frontend(&shared,&session.terminal,&mut worker_owner);
        assert!(!shared.frontend_pointer_clear.load(std::sync::atomic::Ordering::Acquire));
        assert!(!mutex(&session.terminal).selection_exists());
        let bytes:Vec<u8>=mutex(&shared.commands).input.drain(..).collect();
        assert_eq!(bytes,b"\x1b[<0;2;2M");
        e.kind=MOUSE_RELEASE;e.buttons=0;
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),1);
        assert_eq!((pane.app_buttons,pane.local_buttons,plan.reports),(0,0,1));
        let report=unsafe{reports[0].assume_init()};
        assert_eq!((report.action,report.button,report.pressed),(1,1,0));
        drain_frontend(&shared,&session.terminal,&mut worker_owner);
        let bytes:Vec<u8>=mutex(&shared.commands).input.drain(..).collect();
        assert_eq!(bytes,b"\x1b[<0;2;2m");

        // A later real local drag before the accepted wire batch drains
        // retires the pending clear itself. Old batches remain wire-only.
        let m=snapshot(&session);
        e.kind=MOUSE_PRESS;e.button=LEFT;e.buttons=LEFT;e.mods=0;e.generation=m.generation;e.mode=m.mode;
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),1);
        e.kind=MOUSE_RELEASE;e.buttons=0;
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),1);
        assert!(shared.frontend_pointer_clear.load(std::sync::atomic::Ordering::Acquire));
        e.kind=MOUSE_PRESS;e.button=LEFT;e.buttons=LEFT;e.mods=CTRL|SHIFT;e.x=8.;e.y=0.;
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),1);
        e.kind=MOUSE_MOVE;e.button=0;e.x=40.;
        assert_eq!(send(&mut pane,&mut session,&e,&mut plan,&mut reports),1);
        assert_ne!(mutex(&session.terminal).selection_projection().visible,0);
        assert!(!shared.frontend_pointer_clear.load(std::sync::atomic::Ordering::Acquire));
        let new=mutex(&session.terminal).selection_projection();
        drain_frontend(&shared,&session.terminal,&mut worker_owner);
        assert_eq!(mutex(&session.terminal).selection_projection(),new);
        let bytes:Vec<u8>=mutex(&shared.commands).input.drain(..).collect();
        assert_eq!(bytes,b"\x1b[<0;2;2M\x1b[<0;2;2m");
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
        let mut worker_owner=MytermPaneUi::default();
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
            (&b"\x1b[?1003h\x1b[?1006h"[..], 0, 120, &b"\x1b[<64;1;1M"[..], 0, 1),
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
            drain_frontend(&shared,&session.terminal,&mut worker_owner);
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
        assert_eq!(std::mem::size_of::<MytermPaneMouseEvent>(),104);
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
