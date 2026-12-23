//! Stable selection endpoints, owned by a terminal and used only under its
//! existing mutex. Never install a Ghostty render selection: that marks the
//! entire screen dirty on every drag, defeating partial row repaint.
use crate::ghostty_ffi::*;
use std::{ffi::c_void, mem::size_of, ptr};

const COPY_LIMIT: usize = 16 * 1024 * 1024;
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct Projection {
    pub state: u32,
    pub visible: u32,
    pub first: u32,
    pub last: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SelectOp {
    None,
    Start(u32, u32),
    Arm(u32),
    BeginDrag(u32),
    CancelArm,
    Extend(u32, bool),
    Clear,
}

type Coord = (u32, u16); // screen row, column, lexicographic
fn point(tag: GhosttyPointTag, c: Coord) -> GhosttyPoint {
    GhosttyPoint {
        tag,
        value: GhosttyPointValue {
            coordinate: GhosttyPointCoordinate { x: c.1, y: c.0 },
        },
    }
}
fn coord(p: GhosttyPointCoordinate) -> Coord {
    (p.y, p.x)
}
fn reference(t: GhosttyTerminal, tag: GhosttyPointTag, c: Coord) -> Option<GhosttyGridRef> {
    let mut r = GhosttyGridRef::default();
    (unsafe { ghostty_terminal_grid_ref(t, point(tag, c), &mut r) } == GHOSTTY_SUCCESS).then_some(r)
}
fn screen_point(t: GhosttyTerminal, r: &GhosttyGridRef) -> Option<Coord> {
    let mut p = GhosttyPointCoordinate::default();
    (unsafe { ghostty_terminal_point_from_grid_ref(t, r, GHOSTTY_POINT_TAG_SCREEN, &mut p) }
        == GHOSTTY_SUCCESS)
        .then_some(coord(p))
}
fn screen(t: GhosttyTerminal) -> Option<GhosttyTerminalScreen> {
    let mut key = 0;
    (unsafe {
        ghostty_terminal_get(
            t,
            GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN,
            (&mut key as *mut GhosttyTerminalScreen).cast(),
        )
    } == GHOSTTY_SUCCESS)
        .then_some(key)
}
fn cell_width(r: &GhosttyGridRef) -> Option<GhosttyCellWide> {
    let mut cell = 0;
    let mut wide = 0;
    (unsafe { ghostty_grid_ref_cell(r, &mut cell) } == GHOSTTY_SUCCESS
        && unsafe {
            ghostty_cell_get(
                cell,
                GHOSTTY_CELL_DATA_WIDE,
                (&mut wide as *mut GhosttyCellWide).cast(),
            )
        } == GHOSTTY_SUCCESS)
        .then_some(wide)
}
struct Pin(GhosttyTrackedGridRef);
impl Pin {
    fn new(t: GhosttyTerminal, c: Coord) -> Option<Self> {
        Self::new_at(t, GHOSTTY_POINT_TAG_SCREEN, c)
    }
    fn new_at(t: GhosttyTerminal, tag: GhosttyPointTag, c: Coord) -> Option<Self> {
        let mut p = ptr::null_mut();
        (unsafe { ghostty_terminal_grid_ref_track(t, point(tag, c), &mut p) } == GHOSTTY_SUCCESS
            && !p.is_null())
        .then_some(Self(p))
    }
    fn valid(&self) -> bool {
        unsafe { ghostty_tracked_grid_ref_has_value(self.0) }
    }
    fn get(&self) -> Option<Coord> {
        let mut p = GhosttyPointCoordinate::default();
        (unsafe { ghostty_tracked_grid_ref_point(self.0, GHOSTTY_POINT_TAG_SCREEN, &mut p) }
            == GHOSTTY_SUCCESS)
            .then_some(coord(p))
    }
    fn viewport(&self, cols: u32, rows: u32) -> Option<i64> {
        let mut p = GhosttyPointCoordinate::default();
        match unsafe { ghostty_tracked_grid_ref_point(self.0, GHOSTTY_POINT_TAG_VIEWPORT, &mut p) }
        {
            GHOSTTY_SUCCESS => Some(
                (i64::from(p.y) * i64::from(cols) + i64::from(p.x))
                    .min(i64::from(cols) * i64::from(rows)),
            ),
            GHOSTTY_NO_VALUE => Some(-1),
            _ => None,
        }
    }
    fn set(&mut self, t: GhosttyTerminal, c: Coord) -> bool {
        self.get() == Some(c)
            || unsafe {
                ghostty_tracked_grid_ref_set(self.0, t, point(GHOSTTY_POINT_TAG_SCREEN, c))
            } == GHOSTTY_SUCCESS
    }
}
impl Drop for Pin {
    fn drop(&mut self) {
        unsafe { ghostty_tracked_grid_ref_free(self.0) }
    }
}
struct Range {
    first: Pin,
    last: Option<Pin>,
    end: Pin,
    reverse: bool,
    mode: u32,
    screen: GhosttyTerminalScreen,
}
impl Range {
    fn anchor(&self) -> &Pin {
        if self.reverse {
            self.last.as_ref().unwrap_or(&self.first)
        } else {
            &self.first
        }
    }
    fn valid(&self, t: GhosttyTerminal) -> bool {
        screen(t) == Some(self.screen)
            && self.first.valid()
            && self.last.as_ref().is_none_or(Pin::valid)
            && self.end.valid()
    }
    fn resolved(&self, t: GhosttyTerminal) -> Option<(Coord, Coord)> {
        if !self.valid(t) {
            return None;
        }
        let a = self.anchor().get()?;
        let b = self.end.get()?;
        Some((a.min(b), a.max(b)))
    }
}
struct Presented {
    top: Pin,
    screen: GhosttyTerminalScreen,
    generation: u64,
    cols: u32,
    rows: u32,
}
#[derive(Default)]
pub(super) struct HistorySelection {
    range: Option<Range>,
    armed: Option<(Pin,GhosttyTerminalScreen)>,
    presented: Option<Presented>,
    expired: bool,
}
struct CopyOutput {
    bytes: Vec<u8>,
    error: u32,
    limit: usize,
}
unsafe extern "C" fn append_copy(user: *mut c_void, data: *const u8, len: usize) -> bool {
    let Some(o) = (unsafe { user.cast::<CopyOutput>().as_mut() }) else {
        return false;
    };
    if len == 0 {
        return true;
    }
    if data.is_null() {
        o.error = 4;
        return false;
    }
    if o.bytes.len().checked_add(len).is_none_or(|n| n > o.limit) {
        o.error = 3;
        return false;
    }
    let required = o.bytes.len() + len;
    if required > o.bytes.capacity() {
        let cap = required
            .checked_next_power_of_two()
            .unwrap_or(o.limit)
            .min(o.limit);
        if o.bytes.try_reserve_exact(cap - o.bytes.len()).is_err() {
            o.error = 4;
            return false;
        }
    }
    o.bytes
        .extend_from_slice(unsafe { std::slice::from_raw_parts(data, len) });
    true
}
impl HistorySelection {
    pub fn clear(&mut self) {
        self.range = None;
        self.armed = None;
        self.presented = None;
        self.expired = false;
    }
    fn expire(&mut self) {
        self.range = None;
        self.armed = None;
        self.presented = None;
        self.expired = true;
    }
    pub fn invalidate_presented(&mut self) {
        self.presented = None;
    }
    pub fn exists(&mut self, t: GhosttyTerminal) -> bool {
        if self.range.as_ref().is_some_and(|r| !r.valid(t)) {
            self.expire();
        }
        self.range.is_some()
    }
    // Only an active drag or selection owns a presented-top pin. This follows the
    // previously displayed rows through concurrent PTY scroll, without
    // allocating or tracking anything on ordinary unselected frames.
    pub fn note_presented(&mut self, t: GhosttyTerminal, cols: u32, rows: u32, generation: u64) {
        if !self.exists(t) && !self.armed.as_ref().is_some_and(|(pin,key)|pin.valid()&&screen(t)==Some(*key)) {
            return;
        }
        let Some(key) = screen(t) else {
            return;
        };
        if let Some(old) = self.presented.as_mut() {
            // Use the actual viewport pin, not scrollbar.offset (disabled
            // scrollback reports offset zero even with page-rounded history).
            if old.screen == key
                && ((old.top.valid() && old.top.viewport(cols, rows) == Some(0))
                    || unsafe {
                        ghostty_tracked_grid_ref_set(
                            old.top.0,
                            t,
                            point(GHOSTTY_POINT_TAG_VIEWPORT, (0, 0)),
                        )
                    } == GHOSTTY_SUCCESS)
            {
                old.generation = generation;
                old.cols = cols;
                old.rows = rows;
                return;
            }
        }
        self.presented = Pin::new_at(t, GHOSTTY_POINT_TAG_VIEWPORT, (0, 0)).map(|top| Presented {
            top,
            screen: key,
            generation,
            cols,
            rows,
        });
    }
    pub fn presented_top(
        &mut self,
        t: GhosttyTerminal,
        generation: u64,
        cols: u32,
        rows: u32,
    ) -> Option<Coord> {
        if !self.exists(t) && !self.armed.as_ref().is_some_and(|(pin,key)|pin.valid()&&screen(t)==Some(*key)) {
            return None;
        }
        let p = self.presented.as_ref()?;
        if p.generation != generation
            || p.cols != cols
            || p.rows != rows
            || screen(t) != Some(p.screen)
        {
            return None;
        }
        p.top.get().filter(|c| c.1 == 0)
    }
    // Resolve a viewport target or its previously displayed tracked top
    // under the lock. Never mutate the raw GridRef's internal coordinates.
    fn target(
        t: GhosttyTerminal,
        index: u32,
        cols: u32,
        rows: u32,
        top: Option<Coord>,
    ) -> Option<(Coord, GhosttyGridRef)> {
        if cols == 0 || index >= cols.checked_mul(rows)? {
            return None;
        }
        let row = index / cols;
        let mut col = (index % cols) as u16;
        let (tag, row) = if let Some(top) = top {
            (GHOSTTY_POINT_TAG_SCREEN, top.0.checked_add(row)?)
        } else {
            (GHOSTTY_POINT_TAG_VIEWPORT, row)
        };
        let mut r = reference(t, tag, (row, col))?;
        if col > 0 && cell_width(&r) == Some(GHOSTTY_CELL_WIDE_SPACER_TAIL) {
            col -= 1;
            r = reference(t, tag, (row, col))?;
        }
        Some((screen_point(t, &r)?, r))
    }
    fn bounds(t: GhosttyTerminal, c: Coord, r: GhosttyGridRef, mode: u32) -> (Coord, Coord) {
        let mut s = GhosttySelection::default();
        let ok = match mode {
            1 => {
                let o = GhosttyTerminalSelectWordOptions {
                    size: size_of::<GhosttyTerminalSelectWordOptions>(),
                    ref_: r,
                    ..Default::default()
                };
                (unsafe { ghostty_terminal_select_word(t, &o, &mut s) }) == GHOSTTY_SUCCESS
            }
            2 => {
                let o = GhosttyTerminalSelectLineOptions {
                    size: size_of::<GhosttyTerminalSelectLineOptions>(),
                    ref_: r,
                    ..Default::default()
                };
                (unsafe { ghostty_terminal_select_line(t, &o, &mut s) }) == GHOSTTY_SUCCESS
            }
            _ => false,
        };
        if ok {
            if let (Some(a), Some(b)) = (screen_point(t, &s.start), screen_point(t, &s.end)) {
                return (a.min(b), a.max(b));
            }
        }
        (c, c)
    }
    pub fn apply(&mut self, t: GhosttyTerminal, op: SelectOp, cols: u32, rows: u32) -> bool {
        self.apply_at(t, op, cols, rows, None)
    }
    pub fn apply_at(
        &mut self,
        t: GhosttyTerminal,
        op: SelectOp,
        cols: u32,
        rows: u32,
        top: Option<Coord>,
    ) -> bool {
        match op {
            SelectOp::None => return true,
            SelectOp::Clear => {
                self.clear();
                return true;
            }
            SelectOp::CancelArm=>{
                self.armed=None;
                if self.range.is_none(){self.presented=None;}
                return true;
            }
            SelectOp::Arm(i)=>{
                let Some((p,_))=Self::target(t,i,cols,rows,top) else{return false;};
                let Some(key)=screen(t) else{return false;};
                // Press clears any prior highlight, but tracks its original
                // grid cell without publishing a selection or clipboard data.
                self.clear();
                let Some(pin)=Pin::new(t,p) else{return false;};
                self.armed=Some((pin,key));
            }
            SelectOp::BeginDrag(i)=>{
                let Some((anchor,key))=self.armed.take() else{self.presented=None;return false;};
                let Some((p,_))=Self::target(t,i,cols,rows,top) else{self.presented=None;return false;};
                if screen(t)!=Some(key)||!anchor.valid(){self.presented=None;return false;}
                let Some(a)=anchor.get() else{self.presented=None;return false;};
                let Some(end)=Pin::new(t,p) else{self.presented=None;return false;};
                self.range=Some(Range{first:anchor,last:None,end,reverse:p<a,mode:0,screen:key});
                self.expired=false;
            }
            SelectOp::Start(i, mode) => {
                let Some((p, r)) = Self::target(t, i, cols, rows, top) else {
                    return false;
                };
                let (a, b) = Self::bounds(t, p, r, mode);
                let Some(screen) = screen(t) else {
                    return false;
                };
                let Some(first) = Pin::new(t, a) else {
                    return false;
                };
                let last = if mode != 0 {
                    let Some(pin) = Pin::new(t, b) else {
                        return false;
                    };
                    Some(pin)
                } else {
                    None
                };
                let Some(end) = Pin::new(t, b) else {
                    return false;
                };
                self.armed=None;
                self.range = Some(Range {
                    first,
                    last,
                    end,
                    reverse: false,
                    mode,
                    screen,
                });
                self.expired = false;
            }
            SelectOp::Extend(i, shift) => {
                if !self.exists(t) {
                    return false;
                }
                let Some((p, r)) = Self::target(t, i, cols, rows, top) else {
                    return false;
                };
                let s = self.range.as_mut().unwrap();
                if shift {
                    // Move the endpoint first, so OOM leaves the prior
                    // anchor and word/line state completely unchanged.
                    if !s.end.set(t, p) {
                        return false;
                    }
                    if s.reverse {
                        if let Some(last) = s.last.take() {
                            s.first = last;
                        }
                    } else {
                        s.last = None;
                    }
                    s.reverse = false;
                    s.mode = 0;
                    return true;
                }
                let Some(a) = s.first.get() else {
                    self.expire();
                    return false;
                };
                let b = s.last.as_ref().and_then(Pin::get).unwrap_or(a);
                let (reverse, target) = if s.mode == 0 {
                    (false, p)
                } else {
                    let (lo, hi) = Self::bounds(t, p, r, s.mode);
                    if p < a {
                        (true, lo)
                    } else if p > b {
                        (false, hi)
                    } else {
                        (false, b)
                    }
                };
                if !s.end.set(t, target) {
                    return false;
                }
                s.reverse = reverse;
            }
        }
        true
    }
    pub fn projection(&mut self, t: GhosttyTerminal, cols: u32, rows: u32) -> Projection {
        if !self.exists(t) {
            return Projection {
                state: if self.expired { 2 } else { 0 },
                ..Default::default()
            };
        }
        if cols == 0 || rows == 0 {
            return Projection {
                state: 1,
                ..Default::default()
            };
        }
        let r = self.range.as_ref().unwrap();
        // VIEWPORT lookup is relative to its current top. NO_VALUE for a
        // valid active-screen pin means it precedes the viewport. Pins after
        // its bottom resolve to y>=rows. This avoids traversing full history
        // for a visible selection on every paint.
        let (Some(a), Some(b)) = (r.anchor().viewport(cols, rows), r.end.viewport(cols, rows))
        else {
            self.expire();
            return Projection {
                state: 2,
                ..Default::default()
            };
        };
        let first = a.min(b).max(0);
        let end = a.max(b);
        let limit = i64::from(cols) * i64::from(rows) - 1;
        let mut last = end.min(limit);
        // A selected double-width glyph includes its trailing display cell,
        // even though the logical copy endpoint remains on the glyph itself.
        if end == last && last >= 0 && last % i64::from(cols) + 1 < i64::from(cols) {
            let row = (last / i64::from(cols)) as u32;
            let col = (last % i64::from(cols)) as u16;
            if reference(t, GHOSTTY_POINT_TAG_VIEWPORT, (row, col))
                .as_ref()
                .and_then(cell_width)
                == Some(GHOSTTY_CELL_WIDE_WIDE)
            {
                last += 1;
            }
        }
        if first > last {
            Projection {
                state: 1,
                ..Default::default()
            }
        } else {
            Projection {
                state: 1,
                visible: 1,
                first: first as u32,
                last: last as u32,
            }
        }
    }
    // Status 0=no active selection, 1=success, 2=discarded, 3=too large,
    // 4=formatter/allocation error. No partial clipboard output on failure.
    pub fn copy(&mut self, t: GhosttyTerminal) -> Result<Vec<u8>, u32> {
        if !self.exists(t) {
            return Err(if self.expired { 2 } else { 0 });
        }
        let (a, b) = self
            .range
            .as_ref()
            .and_then(|r| r.resolved(t))
            .ok_or(2u32)?;
        let start = reference(t, GHOSTTY_POINT_TAG_SCREEN, a).ok_or(2u32)?;
        let end = reference(t, GHOSTTY_POINT_TAG_SCREEN, b).ok_or(2u32)?;
        let selection = GhosttySelection {
            start,
            end,
            rectangle: false,
        };
        let mut f = ptr::null_mut();
        if unsafe { ghostty_formatter_terminal_new(ptr::null(), &mut f, t) } != GHOSTTY_SUCCESS
            || f.is_null()
        {
            return Err(4);
        }
        struct Format(GhosttyFormatter);
        impl Drop for Format {
            fn drop(&mut self) {
                unsafe { ghostty_formatter_free(self.0) }
            }
        }
        let f = Format(f);
        let yes = true;
        let extras: GhosttyFormatterExtras = 0;
        let set=|opt,value:*const c_void|unsafe{ghostty_formatter_set(f.0,opt,value)}==GHOSTTY_SUCCESS;
        if !set(GHOSTTY_FORMATTER_OPT_UNWRAP, (&yes as *const bool).cast())
            || !set(GHOSTTY_FORMATTER_OPT_TRIM, (&yes as *const bool).cast())
            || !set(
                GHOSTTY_FORMATTER_OPT_EXTRAS,
                (&extras as *const GhosttyFormatterExtras).cast(),
            )
            || !set(
                GHOSTTY_FORMATTER_OPT_SELECTION,
                (&selection as *const GhosttySelection).cast(),
            )
        {
            return Err(4);
        }
        let mut o = CopyOutput {
            bytes: Vec::new(),
            error: 0,
            limit: COPY_LIMIT,
        };
        let writer = GhosttyWriter {
            write: Some(append_copy),
            userdata: (&mut o as *mut CopyOutput).cast(),
        };
        if unsafe { ghostty_formatter_format(f.0, writer) } != GHOSTTY_SUCCESS {
            return Err(if o.error == 0 { 4 } else { o.error });
        }
        Ok(o.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Terminal(GhosttyTerminal);
    impl Terminal {
        fn new(cols: u16, rows: u16) -> Self {
            let mut t = ptr::null_mut();
            assert_eq!(
                unsafe { ghostty_terminal_new(ptr::null(), &mut t, cols, rows) },
                GHOSTTY_SUCCESS
            );
            Self(t)
        }
        fn write(&self, s: &str) {
            unsafe { ghostty_terminal_vt_write(self.0, s.as_ptr(), s.len()) };
        }
        fn scroll(&self, row: usize) {
            let mut v = GhosttyTerminalScrollViewport::default();
            v.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_ROW;
            v.value.row = row;
            assert_eq!(
                unsafe { ghostty_terminal_scroll_viewport(self.0, v) },
                GHOSTTY_SUCCESS
            );
        }
    }
    impl Drop for Terminal {
        fn drop(&mut self) {
            unsafe { ghostty_terminal_free(self.0) }
        }
    }
    #[test]
    fn armed_click_hidden_then_drag_tracks_history(){
        let t=Terminal::new(8,3);
        for row in 0..12{if row!=0{t.write("\r\n");}t.write(&format!("row{row:02}"));}
        let mut s=HistorySelection::default();
        assert!(s.apply(t.0,SelectOp::Arm(4),8,3));
        assert_eq!(s.projection(t.0,8,3),Projection::default());assert_eq!(s.copy(t.0),Err(0));
        s.note_presented(t.0,8,3,1);
        assert!(s.apply(t.0,SelectOp::CancelArm,8,3));
        assert!(s.armed.is_none()&&s.presented.is_none());
        assert!(s.apply(t.0,SelectOp::Arm(4),8,3));
        t.scroll(5);
        assert!(s.apply(t.0,SelectOp::BeginDrag(0),8,3));
        assert_eq!(s.copy(t.0).unwrap(),b"row05\nrow06\nrow07\nrow08\nrow09");
    }
    #[test]
    fn cross_scroll_selection_survives_offscreen_and_copies() {
        let t = Terminal::new(8, 3);
        for row in 0..12 {
            if row != 0 {
                t.write("\r\n");
            }
            t.write(&format!("row{row:02}"));
        }
        let mut s = HistorySelection::default();
        // Bottom viewport starts at row09; start at its last character.
        assert!(s.apply(t.0, SelectOp::Start(4, 0), 8, 3));
        t.scroll(5);
        assert!(s.apply(t.0, SelectOp::Extend(0, false), 8, 3));
        assert_eq!(
            s.projection(t.0, 8, 3),
            Projection {
                state: 1,
                visible: 1,
                first: 0,
                last: 23
            }
        );
        let expected = b"row05\nrow06\nrow07\nrow08\nrow09";
        assert_eq!(s.copy(t.0).unwrap(), expected);
        t.scroll(0);
        assert_eq!(
            s.projection(t.0, 8, 3),
            Projection {
                state: 1,
                ..Default::default()
            }
        );
        assert_eq!(s.copy(t.0).unwrap(), expected);
        t.scroll(9);
        assert_eq!(
            s.projection(t.0, 8, 3),
            Projection {
                state: 1,
                visible: 1,
                first: 0,
                last: 4
            }
        );
    }
    #[test]
    fn displayed_drag_target_tracks_concurrent_pty_scroll() {
        let t = Terminal::new(8, 3);
        for row in 0..6 {
            if row != 0 {
                t.write("\r\n");
            }
            t.write(&format!("row{row:02}"));
        }
        let mut s = HistorySelection::default();
        assert!(s.apply(t.0, SelectOp::Start(0, 0), 8, 3));
        s.note_presented(t.0, 8, 3, 100);
        for row in 6..9 {
            t.write(&format!("\r\nrow{row:02}"));
        }
        let top = s.presented_top(t.0, 100, 8, 3).unwrap();
        assert_eq!(top, (3, 0));
        assert!(s.apply_at(t.0, SelectOp::Extend(20, false), 8, 3, Some(top)));
        assert_eq!(s.copy(t.0).unwrap(), b"row03\nrow04\nrow05");
        assert_eq!(
            s.projection(t.0, 8, 3),
            Projection {
                state: 1,
                ..Default::default()
            }
        );
        assert!(s.presented_top(t.0, 101, 8, 3).is_none());
    }
    #[test]
    fn presented_top_is_actual_viewport_even_without_scrollback() {
        let t = Terminal::new(8, 3);
        let zero = 0usize;
        assert_eq!(
            unsafe {
                ghostty_terminal_set(
                    t.0,
                    GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES,
                    (&zero as *const usize).cast(),
                )
            },
            GHOSTTY_SUCCESS
        );
        for row in 0..30 {
            if row != 0 {
                t.write("\r\n");
            }
            t.write(&format!("row{row:02}"));
        }
        let mut s = HistorySelection::default();
        assert!(s.apply(t.0, SelectOp::Start(0, 0), 8, 3));
        let r = reference(t.0, GHOSTTY_POINT_TAG_VIEWPORT, (0, 0)).unwrap();
        let expected = screen_point(t.0, &r).unwrap();
        s.note_presented(t.0, 8, 3, 44);
        assert_eq!(s.presented_top(t.0, 44, 8, 3), Some(expected));
    }
    #[test]
    fn softwrap_grapheme_reflow_and_alternate_screen() {
        let t = Terminal::new(5, 3);
        t.write("a界éFG");
        let mut s = HistorySelection::default();
        assert!(s.apply(t.0, SelectOp::Start(2, 0), 5, 3)); // wide tail maps to head
        assert_eq!(
            s.projection(t.0, 5, 3),
            Projection {
                state: 1,
                visible: 1,
                first: 1,
                last: 2
            }
        );
        assert_eq!(s.copy(t.0).unwrap(), "界".as_bytes());
        assert!(s.apply(t.0, SelectOp::Start(0, 0), 5, 3));
        assert!(s.apply(t.0, SelectOp::Extend(5, false), 5, 3));
        let text = s.copy(t.0).unwrap();
        assert_eq!(text, "a界éFG".as_bytes());
        assert_eq!(
            unsafe { ghostty_terminal_resize(t.0, 8, 3, 8, 16) },
            GHOSTTY_SUCCESS
        );
        assert_eq!(s.copy(t.0).unwrap(), text);
        t.write("\x1b[?1049h");
        assert_eq!(s.projection(t.0, 8, 3).state, 2);
        assert_eq!(s.copy(t.0), Err(2));
        t.write("\x1b[?1049l");
        assert_eq!(s.copy(t.0), Err(2));
    }
    #[test]
    fn long_copy_keeps_cold_pages_compressed() {
        let t = Terminal::new(80, 24);
        let lines = 11000usize;
        let bytes = 128 * 1024 * 1024usize;
        for (key, val) in [
            (GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES, lines),
            (GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, bytes),
        ] {
            assert_eq!(
                unsafe { ghostty_terminal_set(t.0, key, (&val as *const usize).cast()) },
                GHOSTTY_SUCCESS
            );
        }
        let mut expected = String::new();
        for n in 0..10000 {
            let line = format!("history {n:05} 漢 é");
            if n > 0 {
                t.write("\r\n");
                expected.push('\n');
            }
            t.write(&line);
            expected.push_str(&line);
        }
        let mut s = HistorySelection::default();
        // Cell width: ASCII "history 99999 " (14), wide CJK (2),
        // space (1), grapheme e+acute (1) => final visible cell 17.
        assert!(s.apply(t.0, SelectOp::Start(23 * 80 + 17, 0), 80, 24));
        t.scroll(0);
        assert!(s.apply(t.0, SelectOp::Extend(0, false), 80, 24));
        t.scroll(10000 - 24);
        let mut result = GHOSTTY_TERMINAL_COMPRESSION_RESULT_UNSUPPORTED;
        assert_eq!(
            unsafe {
                ghostty_terminal_compress(t.0, GHOSTTY_TERMINAL_COMPRESSION_MODE_FULL, &mut result)
            },
            GHOSTTY_SUCCESS
        );
        let memory = || {
            let mut m = GhosttyTerminalMemoryUsage {
                size: size_of::<GhosttyTerminalMemoryUsage>(),
                ..Default::default()
            };
            assert_eq!(
                unsafe {
                    ghostty_terminal_get(
                        t.0,
                        GHOSTTY_TERMINAL_DATA_MEMORY_USAGE,
                        (&mut m as *mut GhosttyTerminalMemoryUsage).cast(),
                    )
                },
                GHOSTTY_SUCCESS
            );
            m
        };
        let before = memory();
        assert!(before.compression_supported && before.primary_compressed_pages > 10);
        let started = std::time::Instant::now();
        assert_eq!(s.copy(t.0).unwrap(), expected.as_bytes());
        eprintln!(
            "Exact 10k-line history copy: {} bytes in {:.3} ms",
            expected.len(),
            started.elapsed().as_secs_f64() * 1000.
        );
        let after = memory();
        eprintln!(
            "Long clipboard copy compressed pages {} -> {}, resident bytes {} -> {}",
            before.primary_compressed_pages,
            after.primary_compressed_pages,
            before.primary_resident_bytes,
            after.primary_resident_bytes
        );
        assert!(after.primary_compressed_pages + 2 >= before.primary_compressed_pages);
        assert!(after.primary_resident_bytes <= before.primary_resident_bytes + 512 * 1024);
    }
    #[test]
    fn discarded_refs_do_not_select_replacement_and_copy_cap_is_atomic() {
        let t = Terminal::new(20, 3);
        let mut s = HistorySelection::default();
        t.write("old anchor");
        assert!(s.apply(t.0, SelectOp::Start(0, 0), 20, 3));
        let cap = 5usize;
        assert_eq!(
            unsafe {
                ghostty_terminal_set(
                    t.0,
                    GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES,
                    (&cap as *const usize).cast(),
                )
            },
            GHOSTTY_SUCCESS
        );
        for _ in 0..3000 {
            t.write("\r\nreplacement");
        }
        assert_eq!(s.projection(t.0, 20, 3).state, 2);
        assert_eq!(s.copy(t.0), Err(2));
        let mut o = CopyOutput {
            bytes: Vec::new(),
            error: 0,
            limit: 4,
        };
        let ptr = (&mut o as *mut CopyOutput).cast();
        assert!(unsafe { append_copy(ptr, b"abc".as_ptr(), 3) });
        assert!(!unsafe { append_copy(ptr, b"de".as_ptr(), 2) });
        assert_eq!(o.bytes, b"abc");
        assert_eq!(o.error, 3);
    }
}
