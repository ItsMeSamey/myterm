#[path = "image_layers.rs"]
mod image_layers;
use image_layers::{LayerCounts, LayerOffsets, MAX_PLACEMENTS};
use super::{
    MytermCell, MytermDamageSpan, MytermSnapshot, RESPONSE_LIMIT, Shared, Size, default_color, dim,
    history_cap, mutex,
};
use crate::ghostty_ffi::*;
use crate::grapheme_view::{MAX_CLUSTER, OVERFLOW, MytermGraphemes};
use crate::history_selection::{HistorySelection,Projection,SelectOp};
use std::{
    ffi::c_void,
    io,
    mem::{MaybeUninit, size_of},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
const IMAGE_BUDGET: u64 = 8 * 1024 * 1024;
const GLOBAL_IMAGE_BUDGET: u64 = 64 * 1024 * 1024;
static IMAGE_TOTAL: AtomicU64 = AtomicU64::new(0);
const HOLD_TIMEOUT: Duration = Duration::from_millis(150);
// The paint engine shapes contiguous ASCII cells together. Outside the first
// and last changed cells, old and new rows are identical. Only those two
// boundaries can extend the damage span into an adjacent shaping run.
fn ascii_cell(c: MytermCell) -> bool {
    (32..=126).contains(&c.ch) && c.combining[0] == 0 && c.flags & (48|OVERFLOW) == 0
}
struct RowDamage {
    span: MytermDamageSpan,
    extend_left: bool,
    extend_right: bool,
}
impl RowDamage {
    fn new(cols: u16) -> Self {
        Self {
            span: MytermDamageSpan { first: cols, last: 0 },
            extend_left: false,
            extend_right: false,
        }
    }
    #[cfg(test)]
    fn cell(&mut self, x: u16, old: MytermCell, new: MytermCell) -> bool {
        self.cell_with_suffix(x, old, new, false)
    }
    fn cell_with_suffix(&mut self, x: u16, old: MytermCell, new: MytermCell, suffix_changed: bool) -> bool {
        let changed = old != new || suffix_changed;
        if changed {
            let ascii = ascii_cell(old) || ascii_cell(new);
            if self.span.last == 0 {
                self.span.first = x;
                self.extend_left = ascii;
            }
            self.span.last = x + 1;
            self.extend_right = ascii;
        }
        changed
    }
    // Called only once all cells in this row have been compared and emitted.
    fn finish(mut self, row: &[MytermCell]) -> MytermDamageSpan {
        if self.span.last == 0 {
            return MytermDamageSpan::default();
        }
        if self.extend_left {
            while self.span.first != 0 && ascii_cell(row[self.span.first as usize - 1]) {
                self.span.first -= 1;
            }
        }
        if self.extend_right {
            while usize::from(self.span.last) < row.len() && ascii_cell(row[self.span.last as usize]) {
                self.span.last += 1;
            }
        }
        self.span
    }
}

fn mode_new(value: u16, ansi: bool) -> GhosttyMode {
    (value & 0x7fff) | ((ansi as u16) << 15)
}
fn checked(rc: GhosttyResult) -> io::Result<()> {
    if rc == GHOSTTY_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::other(format!("Ghostty VT error {rc}")))
    }
}
fn out<T>(f: impl FnOnce(*mut c_void) -> GhosttyResult) -> Option<T> {
    let mut v = MaybeUninit::<T>::uninit();
    if f(v.as_mut_ptr().cast()) == GHOSTTY_SUCCESS {
        Some(unsafe { v.assume_init() })
    } else {
        None
    }
}
fn rgb(v: u32) -> GhosttyColorRgb {
    GhosttyColorRgb {
        r: (v >> 16) as u8,
        g: (v >> 8) as u8,
        b: v as u8,
    }
}
fn rgb32(v: GhosttyColorRgb) -> u32 {
    ((v.r as u32) << 16) | ((v.g as u32) << 8) | (v.b as u32)
}
// The repr(C) palette entry consists of three initialized u8 fields.
const _: () = assert!(
    size_of::<GhosttyColorRgb>() == 3 && std::mem::align_of::<GhosttyColorRgb>() == 1
);
fn same_palette(a: &[GhosttyColorRgb; 256], b: &[GhosttyColorRgb; 256]) -> bool {
    fn bytes(p: &[GhosttyColorRgb; 256]) -> &[u8] {
        // SAFETY: the asserted layout has no padding. Every byte belongs to
        // an initialized u8 channel, and the slice borrows the array.
        unsafe {
            std::slice::from_raw_parts(
                p.as_ptr().cast::<u8>(),
                size_of::<[GhosttyColorRgb; 256]>(),
            )
        }
    }
    bytes(a) == bytes(b)
}
fn set<T>(t: GhosttyTerminal, key: GhosttyTerminalOption, v: &T) -> io::Result<()> {
    checked(unsafe { ghostty_terminal_set(t, key, (v as *const T).cast()) })
}
fn term_get<T>(t: GhosttyTerminal, key: GhosttyTerminalData) -> Option<T> {
    out(|p| unsafe { ghostty_terminal_get(t, key, p) })
}
unsafe extern "C" fn write_pty(
    _: GhosttyTerminal,
    userdata: *mut c_void,
    data: *const u8,
    len: usize,
) {
    if data.is_null() || userdata.is_null() || len == 0 || len > RESPONSE_LIMIT {
        return;
    }
    let shared = unsafe { &*userdata.cast::<Shared>() };
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    shared.enqueue(bytes, RESPONSE_LIMIT);
}
unsafe extern "C" fn query_size(
    _: GhosttyTerminal,
    userdata: *mut c_void,
    out: *mut GhosttySizeReportSize,
) -> bool {
    if userdata.is_null() || out.is_null() {
        return false;
    }
    let s = unsafe { &*userdata.cast::<Shared>() };
    let size = *mutex(&s.size);
    let (w, h) = s.cell_pixels();
    unsafe {
        out.write(GhosttySizeReportSize {
            rows: size.rows as u16,
            columns: size.cols as u16,
            cell_width: w,
            cell_height: h,
        })
    };
    true
}
// libghostty-vt calls render_hold synchronously, before processing any
// bytes in a newly held frame. Its API explicitly permits RenderState.update
// at this boundary. Checking the hold only at paint time can miss every
// completed frame if end+begin occur in one PTY read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BoundaryCapture { None, Captured, Failed }
#[derive(Clone, Copy)]
struct WriteBoundary {
    terminal: GhosttyTerminal,
    state: GhosttyRenderState,
    outcome: BoundaryCapture,
    notify: bool,
}
thread_local! {
    static WRITE_BOUNDARY: std::cell::Cell<Option<WriteBoundary>> = const { std::cell::Cell::new(None) };
}
struct RestoreWriteBoundary<'a> {
    slot: &'a std::cell::Cell<Option<WriteBoundary>>,
    previous: Option<WriteBoundary>,
}
impl Drop for RestoreWriteBoundary<'_> {
    fn drop(&mut self) { self.slot.set(self.previous); }
}
fn write_at_boundary(terminal: GhosttyTerminal, state: GhosttyRenderState, bytes: &[u8]) -> (BoundaryCapture, bool) {
    WRITE_BOUNDARY.with(|slot| {
        let previous=slot.replace(Some(WriteBoundary{terminal,state,outcome:BoundaryCapture::None,notify:false}));
        let _restore=RestoreWriteBoundary{slot,previous};
        // The caller owns the terminal mutex and the existing Render for
        // this entire call. No pointer escapes the synchronous callback;
        // the thread-local scope cannot affect another terminal.
        unsafe { ghostty_terminal_vt_write(terminal, bytes.as_ptr(), bytes.len()) };
        slot.get().map_or((BoundaryCapture::None,false), |b| (b.outcome,b.notify))
    })
}
unsafe extern "C" fn render_hold(terminal: GhosttyTerminal, userdata: *mut c_void, held: bool) {
    if userdata.is_null() {
        return;
    }
    let s = unsafe { &*userdata.cast::<Shared>() };
    *mutex(&s.hold) = held.then(|| Instant::now() + HOLD_TIMEOUT);
    // A single read can contain hundreds of synchronized frames. Capture
    // each boundary, but don't wake a GUI that cannot take the model lock
    // until this synchronous parse completes. Resize/reset outside a write
    // still need the immediate release notification.
    let deferred = WRITE_BOUNDARY.with(|slot| {
        let Some(mut b) = slot.get() else { return false; };
        if b.terminal != terminal { return false; }
        if !held {
            b.notify = true;
        } else if b.outcome != BoundaryCapture::Failed && s.render_interest.load(Ordering::Acquire) {
            b.outcome = if unsafe { ghostty_render_state_update(b.state, terminal) } == GHOSTTY_SUCCESS {
                b.notify = true;
                BoundaryCapture::Captured
            } else { BoundaryCapture::Failed };
        }
        slot.set(Some(b));
        true
    });
    if !held && !deferred { s.signal_render(); }
}
// The caller has bounded the borrowed source bytes. If that bound, rather
// than the source, ended mid-scalar, omit only the incomplete UTF-8 prefix.
// A complete scalar uses at most four bytes, so inspect at most three
// suffix bytes; malformed complete input still uses normal lossy decoding.
fn trim_truncated_utf8_tail(bytes:&[u8],truncated:bool)->&[u8]{
    if truncated {
        for length in 1..=bytes.len().min(3) {
            let tail=&bytes[bytes.len()-length..];
            if std::str::from_utf8(tail).is_err_and(|e|e.valid_up_to()==0&&e.error_len().is_none()) {
                return &bytes[..bytes.len()-length];
            }
        }
    }
    bytes
}
// Copy borrowed notification text synchronously; strip controls and bound
// malicious PTY output before passing anything to the desktop notification bus.
unsafe fn notification_text(v: GhosttyString, max: usize) -> String {
    if v.ptr.is_null() || v.len == 0 {
        return String::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(v.ptr, v.len.min(max)) };
    let bytes=trim_truncated_utf8_tail(bytes,v.len>max);
    let mut result = String::new();
    for ch in String::from_utf8_lossy(bytes).chars() {
        if (ch.is_control() && ch != '\n' && ch != '\t') || matches!(ch,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
            continue;
        }
        if result.len() + ch.len_utf8() > max {
            break;
        }
        result.push(ch);
    }
    result
}
unsafe extern "C" fn desktop_notice(
    _: GhosttyTerminal,
    data: *mut c_void,
    notice: *const GhosttyTerminalDesktopNotification,
) {
    let (Some(s), Some(n)) = (unsafe { data.cast::<Shared>().as_ref() }, unsafe {
        notice.as_ref()
    }) else {
        return;
    };
    let title = unsafe { notification_text(n.title, 256) };
    let body = unsafe { notification_text(n.body, 2048) };
    if title.is_empty() && body.is_empty() {
        return;
    }
    mutex(&s.notices).push(crate::Notice {
        kind: 1,
        title,
        body,
    });
    s.signal_mailbox();
}
unsafe extern "C" fn bell_notice(_: GhosttyTerminal, data: *mut c_void) {
    let Some(s) = (unsafe { data.cast::<Shared>().as_ref() }) else {
        return;
    };
    mutex(&s.notices).push(crate::Notice {
        kind: 2,
        title: String::new(),
        body: String::new(),
    });
    s.signal_mailbox();
}
unsafe extern "C" fn color_scheme(term:GhosttyTerminal,_:*mut c_void,out:*mut GhosttyColorScheme)->bool{
    let Some(out)=(unsafe{out.as_mut()})else{return false;};
    let bg=term_get::<GhosttyColorRgb>(term,GHOSTTY_TERMINAL_DATA_COLOR_BACKGROUND).unwrap_or(rgb(0));
    *out=if unsafe{ghostty_color_perceived_luminance(&bg)}>=0.5{GHOSTTY_COLOR_SCHEME_LIGHT}else{GHOSTTY_COLOR_SCHEME_DARK};
    true
}
unsafe extern "C" fn xtversion(_:GhosttyTerminal,_:*mut c_void)->GhosttyString{
    const VERSION:&str=concat!("MyTerm ",env!("CARGO_PKG_VERSION"));
    GhosttyString{ptr:VERSION.as_ptr(),len:VERSION.len()}
}
// Preserve split ESC sequences across reads. Skip both pair searches for plain text.
fn output_markers(bytes: &[u8], previous_escape: bool) -> (bool, bool, bool) {
    use memchr::{memchr, memmem};
    let mut command_finished = previous_escape && bytes.first() == Some(&b'\\') || memchr(0x9c, bytes).is_some();
    let mut reset_seen = previous_escape && bytes.first() == Some(&b'c');
    if memchr(0x1b, bytes).is_some() {
        command_finished = command_finished || memmem::find(bytes, b"\x1b\\").is_some();
        reset_seen = reset_seen || memmem::find(bytes, b"\x1bc").is_some();
    }
    (command_finished, reset_seen, bytes.last() == Some(&0x1b))
}
fn note_title(term:GhosttyTerminal,shared:&Shared){
    let Some(raw)=term_get::<GhosttyString>(term,GHOSTTY_TERMINAL_DATA_TITLE)else{return;};
    // Bounded plain display text, never interpreted as a command or local path.
    let mut clean=[0u8;256];let mut n=0;
    if raw.len>0&&!raw.ptr.is_null(){
        let bytes=unsafe{std::slice::from_raw_parts(raw.ptr,raw.len.min(256))};
        let bytes=trim_truncated_utf8_tail(bytes,raw.len>256);
        for ch in String::from_utf8_lossy(bytes).chars(){
            if ch.is_control()||matches!(ch,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {continue;}
            let len=ch.len_utf8();if n+len>clean.len(){break;}
            ch.encode_utf8(&mut clean[n..n+len]);n+=len;
        }
    }
    let value=std::str::from_utf8(&clean[..n]).unwrap_or("");
    let mut title=mutex(&shared.title);
    if title.value==value{return;}
    title.value.clear();title.value.push_str(value);title.changed=true;drop(title);shared.signal_mailbox();
}
unsafe extern "C" fn title_changed(term:GhosttyTerminal,data:*mut c_void){
    if let Some(shared)=unsafe{data.cast::<Shared>().as_ref()}{note_title(term,shared);}
}
/// OSC 52/Kitty text clipboard writes are accepted into a latest-value
/// mailbox per destination. The synchronous borrowed callback never calls Qt
/// or waits on the GUI while the terminal mutex is held. Reads stay denied
/// by leaving the read callback unregistered.
unsafe extern "C" fn clipboard_write(
    _:GhosttyTerminal,data:*mut c_void,request:*const GhosttyClipboardWrite
){
    let (Some(shared),Some(write))=(unsafe{data.cast::<Shared>().as_ref()},unsafe{request.as_ref()})else{return;};
    let result=(||{
        let i=match write.location{
            GHOSTTY_CLIPBOARD_LOCATION_STANDARD=>0,
            GHOSTTY_CLIPBOARD_LOCATION_SELECTION|GHOSTTY_CLIPBOARD_LOCATION_PRIMARY if shared.clipboard_primary.load(Ordering::Acquire)=>1,
            _=>return GHOSTTY_CLIPBOARD_WRITE_RESULT_UNSUPPORTED,
        };
        let bytes=match write.contents_len{
            0=>Vec::new(),
            1=>{
                let Some(c)=(unsafe{write.contents.as_ref()})else{return GHOSTTY_CLIPBOARD_WRITE_RESULT_INVALID_DATA;};
                if c.mime.len>128||c.mime.ptr.is_null(){return GHOSTTY_CLIPBOARD_WRITE_RESULT_INVALID_DATA;}
                let mime=unsafe{std::slice::from_raw_parts(c.mime.ptr,c.mime.len)};
                if !mime.eq_ignore_ascii_case(b"text/plain")&&!mime.eq_ignore_ascii_case(b"text/plain;charset=utf-8"){return GHOSTTY_CLIPBOARD_WRITE_RESULT_UNSUPPORTED;}
                if c.data.len>crate::CLIPBOARD_WRITE_LIMIT||c.data.len!=0&&c.data.ptr.is_null(){return GHOSTTY_CLIPBOARD_WRITE_RESULT_INVALID_DATA;}
                let text=if c.data.len==0{&[][..]}else{unsafe{std::slice::from_raw_parts(c.data.ptr,c.data.len)}};
                if std::str::from_utf8(text).is_err(){return GHOSTTY_CLIPBOARD_WRITE_RESULT_INVALID_DATA;}
                // The GUI takes ownership under this same lock. Reuse only
                // unread, short buffers with enough space. Keep large copies and
                // allocations outside the lock and never retain a large paste
                // for a subsequent small write.
                const REUSE_LIMIT: usize = 4096;
                if !text.is_empty() && text.len() <= REUSE_LIMIT {
                    let mut pending = mutex(&shared.clipboard);
                    if let Some(item) = &mut pending[i] {
                        if (text.len()..=REUSE_LIMIT).contains(&item.bytes.capacity()) {
                            item.bytes.clear();
                            item.bytes.extend_from_slice(text);
                            item.serial = crate::next_clipboard_serial();
                            drop(pending);
                            shared.signal_mailbox();
                            return GHOSTTY_CLIPBOARD_WRITE_RESULT_SUCCESS;
                        }
                    }
                }
                let mut bytes=Vec::new();
                if bytes.try_reserve_exact(text.len()).is_err(){return GHOSTTY_CLIPBOARD_WRITE_RESULT_IO_ERROR;}
                bytes.extend_from_slice(text);bytes
            }
            _=>return GHOSTTY_CLIPBOARD_WRITE_RESULT_UNSUPPORTED,
        };
        let mut pending=mutex(&shared.clipboard);
        let old = pending[i].replace(crate::PendingClipboard{serial:crate::next_clipboard_serial(),bytes});
        drop(pending);
        shared.signal_mailbox();
        drop(old);
        GHOSTTY_CLIPBOARD_WRITE_RESULT_SUCCESS
    })();
    if let Some(reply)=write.reply{unsafe{reply(request,&GhosttyClipboardWriteReply{size:size_of::<GhosttyClipboardWriteReply>(),result,remember:false})};}
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoundaryState { Ready, Failed, AwaitingCapture }
struct Render {
    state: GhosttyRenderState,
    rows: GhosttyRenderStateRowIterator,
    cells: GhosttyRenderStateRowCells,
    images: GhosttyRenderStateImageIterator,
    generation: u64,
    boundary_state: BoundaryState,
    placements: Vec<Placement>,
    placements_next: Vec<Placement>,
    placement_layers: LayerOffsets,
    placements_revision: u64,
    image_key: Option<(u64, Option<GhosttyTerminalScreen>, (u32,u32))>,
    image_complete: bool,
    snapshot_colors: Option<GhosttyRenderStateColors>,
}
impl Render {
    fn clear_placements(&mut self) {
        for buffer in [&mut self.placements, &mut self.placements_next] {
            buffer.clear();
            if buffer.capacity() > 64 { *buffer = Vec::new(); }
        }
        self.placement_layers = LayerOffsets::default();
    }
    fn new() -> io::Result<Self> {
        let mut r = Self {
            state: ptr::null_mut(),
            rows: ptr::null_mut(),
            cells: ptr::null_mut(),
            images: ptr::null_mut(),
            generation: 0,
            boundary_state: BoundaryState::Ready,
            placements: vec![],
            placements_next: vec![],
            placement_layers: LayerOffsets::default(),
            placements_revision: 0,
            image_key: None,
            image_complete: false,
            snapshot_colors: None,
        };
        unsafe {
            checked(ghostty_render_state_new(ptr::null(), &mut r.state))?;
            checked(ghostty_render_state_row_iterator_new(
                ptr::null(),
                &mut r.rows,
            ))?;
            checked(ghostty_render_state_row_cells_new(
                ptr::null(),
                &mut r.cells,
            ))?;
        }
        Ok(r)
    }
    fn cell<T>(&self, key: GhosttyRenderStateRowCellsData) -> Option<T> {
        out(|p| unsafe { ghostty_render_state_row_cells_get(self.cells, key, p) })
    }
}
impl Drop for Render {
    fn drop(&mut self) {
        unsafe {
            if !self.images.is_null() {
                ghostty_render_state_image_iterator_free(self.images);
            }
            if !self.cells.is_null() {
                ghostty_render_state_row_cells_free(self.cells);
            }
            if !self.rows.is_null() {
                ghostty_render_state_row_iterator_free(self.rows);
            }
            if !self.state.is_null() {
                ghostty_render_state_free(self.state);
            }
        }
    }
}
pub(super) struct Backend {
    term: GhosttyTerminal,
    shared: Arc<Shared>,
    render: Option<Render>,
    keyboard: Option<Keyboard>,
    mouse: Option<MouseEncoder>,
    #[cfg(test)] pointer_failures:u8,
    generation: u64,
    selection:HistorySelection,
    history: u32,
    size: Size,
    activity: u64,
    compression_due: Option<Instant>,
    last_image_generation: Option<u64>,
    image_revision: u64,
    last_graphics_damage: crate::MytermImageDamage,
    last_image_screen: Option<GhosttyTerminalScreen>,
    trailing_escape: bool,
    image_bytes: u64,
    #[cfg(test)]
    full_memory_queries: std::cell::Cell<usize>,
    visible: bool,
    started: Instant,
    animation_due: Option<Instant>,
}
unsafe impl Send for Backend {}
impl Backend {
    pub fn new(size: Size, history: u32, shared: Arc<Shared>) -> io::Result<Self> {
        crate::ghostty_png::install()?;
        let mut term = ptr::null_mut();
        unsafe {
            checked(ghostty_terminal_new(
                ptr::null(),
                &mut term,
                size.cols as u16,
                size.rows as u16,
            ))?;
        }
        let mut t = Self {
            term,
            shared,
            render: None,
            keyboard: None,
            mouse: None,
            #[cfg(test)] pointer_failures:0,
            generation: 1,
            selection:HistorySelection::default(),
            history,
            size,
            activity: 0,
            compression_due: None,
            last_image_generation: None,
            image_revision: 0,
            last_graphics_damage: Default::default(),
            last_image_screen: None,
            trailing_escape: false,
            image_bytes: 0,
            #[cfg(test)]
            full_memory_queries: std::cell::Cell::new(0),
            // Only the first full viewport snapshot activates animation.
            visible: false,
            started: Instant::now(),
            animation_due: None,
        };
        unsafe {
            checked(ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_USERDATA,
                Arc::as_ptr(&t.shared).cast(),
            ))?;
            checked(ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_WRITE_PTY,
                write_pty as *const () as *const c_void,
            ))?;
            checked(ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_SIZE,
                query_size as *const () as *const c_void,
            ))?;
            checked(ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_DESKTOP_NOTIFICATION,
                desktop_notice as *const () as *const c_void,
            ))?;
            checked(ghostty_terminal_set(term,GHOSTTY_TERMINAL_OPT_COLOR_SCHEME,color_scheme as *const () as *const c_void))?;
            checked(ghostty_terminal_set(term,GHOSTTY_TERMINAL_OPT_XTVERSION,xtversion as *const () as *const c_void))?;
            checked(ghostty_terminal_set(term,GHOSTTY_TERMINAL_OPT_TITLE_CHANGED,title_changed as *const () as *const c_void))?;
            checked(ghostty_terminal_set(
                term,GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE,clipboard_write as *const () as *const c_void,
            ))?;
            checked(ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_BELL,
                bell_notice as *const () as *const c_void,
            ))?;
            checked(ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_RENDER_HOLD,
                render_hold as *const () as *const c_void,
            ))?;
            checked(ghostty_terminal_set(
                term,
                GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_TEMP_FILE,
                ptr::null(),
            ))?;
        }
        set(term,GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE_MAX_BYTES,&crate::CLIPBOARD_WRITE_LIMIT)?;
        set(term, GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_FILE, &false)?;
        set(
            term,
            GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_MEDIUM_SHARED_MEM,
            &false,
        )?;
        set(
            term,
            GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT,
            &IMAGE_BUDGET,
        )?;
        set(term, GHOSTTY_TERMINAL_OPT_APC_MAX_BYTES, &(64usize * 1024))?;
        set(
            term,
            GHOSTTY_TERMINAL_OPT_APC_MAX_BYTES_KITTY,
            &(256usize * 1024),
        )?;
        set(term, GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND, &rgb(0xffffff))?;
        set(term, GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND, &rgb(0x000000))?;
        // Default to a steady typing caret; applications retain full DECSCUSR
        // authority. CSI 0 q restores this configured default.
        set(
            term,
            GHOSTTY_TERMINAL_OPT_DEFAULT_CURSOR_STYLE,
            &GHOSTTY_CURSOR_STYLE_BAR,
        )?;
        set(term, GHOSTTY_TERMINAL_OPT_DEFAULT_CURSOR_BLINK, &false)?;
        // Match Ghostty's application default (grapheme-width-method=unicode).
        // The embedding API otherwise starts in legacy codepoint-width mode.
        // Set only at creation: DECRST/DECSET 2027 remain application-owned,
        // and RIS restores this configured default rather than forcing it
        // after every output/resize.
        set(term,GHOSTTY_TERMINAL_OPT_MODE_DEFAULT,&GhosttyTerminalModeConfig{
            mode:mode_new(2027,false),value:true,
        })?;
        let cursor_default = b"\x1b[0 q";
        unsafe { ghostty_terminal_vt_write(term, cursor_default.as_ptr(), cursor_default.len()) };
        let palette: [GhosttyColorRgb; 256] = std::array::from_fn(|i| rgb(default_color(i)));
        set(term, GHOSTTY_TERMINAL_OPT_COLOR_PALETTE, &palette)?;
        let name = b"xterm-256color";
        set(
            term,
            GHOSTTY_TERMINAL_OPT_TERMINFO_NAME,
            &GhosttyString {
                ptr: name.as_ptr(),
                len: name.len(),
            },
        )?;
        t.limits(size.cols)?;
        t.resize(size)?;
        t.publish_frontend_mode();
        Ok(t)
    }
    fn limits(&self, cols: u32) -> io::Result<()> {
        let lines = history_cap(self.history, cols);
        set(self.term, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES, &lines)?;
        // Ghostty cells are 8 bytes before page metadata. Allow 12 per logical
        // cell plus page rounding room; never reserve a per-pane unbounded history.
        let bytes = if lines == 0 {
            0
        } else {
            lines
                .saturating_mul(cols as usize)
                .saturating_mul(12)
                .saturating_add(512 * 1024)
                .min(24 * 1024 * 1024)
        };
        set(self.term, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &bytes)
    }
    fn dirty(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
    }
    pub fn write(&mut self, bytes: &[u8]) -> bool {
        let interest=self.shared.render_interest.load(Ordering::Acquire);
        // A failed native update must not expose partly updated render
        // data. A later interested write may retry with a fresh state;
        // this is only an allocation-failure recovery, not a frame copy.
        let mut can_capture=interest&&self.render.is_some();
        if can_capture && self.render.as_ref().is_some_and(|r|r.boundary_state==BoundaryState::Failed) {
            if let Ok(mut fresh)=Render::new(){
                // Retain this fresh, not-yet-admitted state until a real
                // boundary or release; never recreate it per PTY chunk.
                fresh.boundary_state=BoundaryState::AwaitingCapture;
                self.render=Some(fresh);
            }else{can_capture=false;}
        }
        let (captured, notify)=if can_capture{
            write_at_boundary(self.term,self.render.as_ref().unwrap().state,bytes)
        }else{
            unsafe { ghostty_terminal_vt_write(self.term, bytes.as_ptr(), bytes.len()) };
            (BoundaryCapture::None, false)
        };
        match captured{
            BoundaryCapture::Captured=>{
                self.dirty();
                let r=self.render.as_mut().unwrap();
                r.generation=self.generation;
                r.boundary_state=BoundaryState::Ready;
            }
            BoundaryCapture::Failed=>self.render.as_mut().unwrap().boundary_state=BoundaryState::Failed,
            BoundaryCapture::None=>{}
        }
        // The terminal model may contain later, still-held bytes. A
        // boundary snapshot must not certify their selection/image owner.
        self.dirty();
        // Commit protocol contract once after this complete model update,
        // before publishing readiness. GUI may admit while an image/worker
        // holds the model, but cannot see a partially parsed update.
        self.publish_frontend_mode();
        self.observe_activity();
        let (command_finished, reset_seen, trailing_escape) =
            output_markers(bytes, self.trailing_escape);
        if reset_seen{note_title(self.term,&self.shared);}
        self.trailing_escape = trailing_escape;
        self.account_images(command_finished);
        if notify { self.shared.signal_render(); }
        mutex(&self.shared.hold).is_none()
    }
    pub fn resize(&mut self, size: Size) -> io::Result<()> {
        let (w, h) = self.shared.cell_pixels();
        self.limits(size.cols)?;
        unsafe {
            checked(ghostty_terminal_resize(
                self.term,
                size.cols as u16,
                size.rows as u16,
                w,
                h,
            ))?;
        };
        self.size = size;
        self.selection.invalidate_presented();
        self.dirty();
        self.observe_activity();
        self.account_images(false);
        Ok(())
    }
    // Pixel intent can arrive as the PTY command queue retires. Use the
    // actual retained grid, and do not reflow it again if the worker (or a
    // concurrent late caller) already applied the current cell dimensions.
    pub(super) fn refresh_cell_pixels(&mut self) -> io::Result<()> {
        let size = self.viewport_size();
        let (w, h) = self.shared.cell_pixels();
        if term_get::<u32>(self.term, GHOSTTY_TERMINAL_DATA_WIDTH_PX) == Some(size.cols * w)
            && term_get::<u32>(self.term, GHOSTTY_TERMINAL_DATA_HEIGHT_PX) == Some(size.rows * h)
        {
            return Ok(());
        }
        self.resize(size)
    }
    pub fn deadline(&self) -> Option<Instant> {
        [
            *mutex(&self.shared.hold),
            self.compression_due,
            self.animation_due,
        ]
        .into_iter()
        .flatten()
        .min()
    }
    pub fn release_hold(&mut self) {
        let pending = mutex(&self.shared.hold).take();
        if pending.is_some() {
            let mode = GhosttyTerminalModeConfig {
                mode: mode_new(2026, false),
                value: false,
            };
            let _ = set(self.term, GHOSTTY_TERMINAL_OPT_MODE, &mode);
            self.dirty();
            self.shared.signal_render();
        }
    }
    /// DEC alternate-scroll mode (1007) converts vertical wheel movement
    /// into ordinary cursor keys on the alternate screen, but only when
    /// applications have not negotiated a mouse reporting mode. Keep the
    /// mode check and byte enqueue under the terminal lock.
    pub(super) fn alternate_scroll_enabled(&self) -> bool {
        self.mode(1007)
            && term_get::<GhosttyTerminalScreen>(self.term, GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN)
                == Some(GHOSTTY_TERMINAL_SCREEN_ALTERNATE)
            && !term_get::<bool>(self.term, GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING).unwrap_or(false)
    }
    pub(super) fn alternate_scroll(&self, lines: i32) {
        self.prepare_alternate_scroll(lines, |bytes| self.shared.enqueue(bytes, 0));
    }
    /// Encode from the admission-time terminal mode exactly once. Caller
    /// chooses the ordered byte destination without regenerating the gesture.
    pub(super) fn prepare_alternate_scroll(&self, lines: i32, send: impl FnOnce(&[u8]) -> bool) -> bool {
        let seq = [b'\x1b', if self.mode(1) { b'O' } else { b'[' },
            if lines > 0 { b'A' } else { b'B' }];
        let count = lines.unsigned_abs().min(96) as usize;
        let mut bytes = [0u8; 96 * 3];
        for chunk in bytes[..count * 3].chunks_exact_mut(3) {
            chunk.copy_from_slice(&seq);
        }
        // Never emit a partial arrow sequence or a partially queued gesture.
        // A saturated PTY queue may drop the whole gesture as with wheel reports.
        send(&bytes[..count * 3])
    }
    pub(super) fn bracketed_paste(&self) -> bool {
        self.mode(2004)
    }
    pub(super) fn focus_report(&self, gained: bool) -> bool {
        if self.mode(1004) {
            // Protocol responses retain the reserved queue even if an
            // ordinary clipboard/key input has filled the normal budget.
            self.shared.enqueue(if gained { b"\x1b[I" } else { b"\x1b[O" }, RESPONSE_LIMIT)
        } else { true }
    }
    pub(super) fn display_offset(&self) -> u64 {
        term_get::<GhosttyTerminalScrollbar>(self.term, GHOSTTY_TERMINAL_DATA_SCROLLBAR)
            .map_or(0, |s| s.total.saturating_sub(s.len).saturating_sub(s.offset))
    }
    pub fn scroll(&mut self, lines: Option<i32>) {
        let mut behavior: GhosttyTerminalScrollViewport = unsafe { std::mem::zeroed() };
        match lines {
            Some(v) => {
                behavior.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA;
                behavior.value.delta = -(v as isize);
            }
            None => behavior.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_BOTTOM,
        }
        unsafe {
            let _ = ghostty_terminal_scroll_viewport(self.term, behavior);
        };
        self.dirty();
        self.observe_activity();
        self.account_images(false);
    }
    // Map a thumb fraction to the current retained history under the terminal
    // lock. Concurrent PTY output or eviction cannot stale the target range.
    pub fn scroll_fraction(&mut self, numerator:u32, denominator:u32) -> bool {
        if denominator==0 { return false; }
        let Some(sb)=term_get::<GhosttyTerminalScrollbar>(self.term,GHOSTTY_TERMINAL_DATA_SCROLLBAR) else{return false;};
        let history=sb.total.saturating_sub(sb.len);
        let target=(u128::from(history)*u128::from(numerator.min(denominator))/u128::from(denominator)) as u64;
        let delta=i128::from(sb.offset)-i128::from(target);
        // Preserve explicit bottom admission even at the current end. Only
        // the existing no-operation branches suppress the caller's wakes.
        if numerator>=denominator {self.scroll(None);}
        else if delta!=0 {self.scroll(Some(delta.clamp(i128::from(i32::MIN)+1,i128::from(i32::MAX)) as i32));}
        else {return false;}
        true
    }
    pub(super) fn selection_generation(&self)->u64{self.generation}
    pub(super) fn selection_geometry(&self)->(u32,u32){(self.size.cols,self.size.rows)}
    pub(super) fn selection_scroll_offset(&self)->u64{term_get::<GhosttyTerminalScrollbar>(self.term,GHOSTTY_TERMINAL_DATA_SCROLLBAR).map_or(0,|s|s.offset)}
    // All model selection changes hold the terminal mutex. An accepted
    // pointer clear owns the old range immediately, even before the worker
    // consumes its wire batch. A later local operation first retires that
    // pending owner and then establishes its new range.
    pub(super) fn retire_pointer_clear(&mut self)->bool{
        if !self.shared.frontend_pointer_clear.swap(false,Ordering::AcqRel){return false;}
        self.selection.clear();true
    }
    pub(super) fn selection_exists(&mut self)->bool{
        !self.shared.frontend_pointer_clear.load(Ordering::Acquire)&&self.selection.exists(self.term)
    }
    pub(super) fn selection_apply(&mut self,op:SelectOp)->bool{
        self.retire_pointer_clear();self.selection.apply(self.term,op,self.size.cols,self.size.rows)
    }
    pub(super) fn selection_apply_at(&mut self,op:SelectOp,top:Option<(u32,u16)>)->bool{
        self.retire_pointer_clear();self.selection.apply_at(self.term,op,self.size.cols,self.size.rows,top)
    }
    pub(super) fn selection_note_presented(&mut self){self.selection.note_presented(self.term,self.size.cols,self.size.rows,self.generation);}
    pub(super) fn selection_presented_top(&mut self,generation:u64)->Option<(u32,u16)>{self.selection.presented_top(self.term,generation,self.size.cols,self.size.rows)}
    pub(super) fn selection_projection(&mut self)->Projection{
        if self.shared.frontend_pointer_clear.load(Ordering::Acquire){return Projection::default();}
        self.selection.projection(self.term,self.size.cols,self.size.rows)
    }
    pub(super) fn selection_copy(&mut self)->Result<Vec<u8>,u32>{
        if self.shared.frontend_pointer_clear.load(Ordering::Acquire){return Err(0);}
        let copied=self.selection.copy(self.term);self.observe_activity();copied
    }
    pub fn release_render(&mut self) {
        self.render = None;
        self.visible = false;
        self.animation_due = None;
    }
    fn update_render(&mut self) -> io::Result<()> {
        // Any admitted visible or preview snapshot supersedes an old
        // deferred hide. This occurs with the terminal lock held.
        self.shared.cancel_render_release();
        if let Some(r)=self.render.as_ref().filter(|r|r.boundary_state!=BoundaryState::Ready){
            if mutex(&self.shared.hold).is_some(){
                return Err(io::Error::other("synchronized render boundary capture is unavailable"));
            }
            if r.boundary_state==BoundaryState::Failed{self.render=None;}
        }
        if self.render.is_none() {
            self.render = Some(Render::new()?);
        }
        let r = self.render.as_mut().unwrap();
        let mut updated = false;
        if r.generation != self.generation {
            if r.generation == 0 || mutex(&self.shared.hold).is_none() {
                let result=unsafe { checked(ghostty_render_state_update(r.state, self.term)) };
                if result.is_err(){r.boundary_state=BoundaryState::Failed;}
                result?;
                r.generation = self.generation;
                r.boundary_state=BoundaryState::Ready;
                updated = true;
            }
        }
        if updated {
            self.observe_activity();
        }
        Ok(())
    }
    fn mode(&self, num: u16) -> bool {
        let mut m = GhosttyTerminalModeConfig {
            mode: mode_new(num, false),
            value: false,
        };
        unsafe {
            ghostty_terminal_get(
                self.term,
                GHOSTTY_TERMINAL_DATA_MODE,
                (&mut m as *mut GhosttyTerminalModeConfig).cast(),
            ) == GHOSTTY_SUCCESS
                && m.value
        }
    }
    /// Resolve a word with Ghostty's own delimiter and soft-wrap semantics.
    /// All grid references are consumed while the caller holds the terminal mutex.
    pub fn word_range(&self, index: u32) -> Option<(u32, u32)> {
        let cols = self.size.cols;
        let rows = self.size.rows;
        if index >= cols * rows {
            return None;
        }
        let point = |index: u32| GhosttyPoint {
            tag: GHOSTTY_POINT_TAG_VIEWPORT,
            value: GhosttyPointValue {
                coordinate: GhosttyPointCoordinate {
                    x: (index % cols) as u16,
                    y: index / cols,
                },
            },
        };
        let mut reference = GhosttyGridRef::default();
        let mut top = GhosttyGridRef::default();
        unsafe {
            if ghostty_terminal_grid_ref(self.term, point(index), &mut reference) != GHOSTTY_SUCCESS
                || ghostty_terminal_grid_ref(self.term, point(0), &mut top) != GHOSTTY_SUCCESS
            {
                return None;
            }
            let opts = GhosttyTerminalSelectWordOptions {
                size: size_of::<GhosttyTerminalSelectWordOptions>(),
                ref_: reference,
                ..Default::default()
            };
            let mut selected = GhosttySelection::default();
            if ghostty_terminal_select_word(self.term, &opts, &mut selected) != GHOSTTY_SUCCESS {
                return None;
            }
            let screen = |r: &GhosttyGridRef| -> Option<GhosttyPointCoordinate> {
                let mut p = GhosttyPointCoordinate::default();
                (ghostty_terminal_point_from_grid_ref(
                    self.term,
                    r,
                    GHOSTTY_POINT_TAG_SCREEN,
                    &mut p,
                ) == GHOSTTY_SUCCESS)
                    .then_some(p)
            };
            let top = screen(&top)?.y;
            let viewport = |r: &GhosttyGridRef| -> Option<u32> {
                let p = screen(r)?;
                if p.y < top {
                    return Some(0);
                }
                let y = p.y - top;
                if y >= rows {
                    return Some(cols * rows - 1);
                }
                Some(y * cols + u32::from(p.x).min(cols - 1))
            };
            let a = viewport(&selected.start)?;
            let b = viewport(&selected.end)?;
            Some((a.min(b), a.max(b)))
        }
    }
    pub(super) fn modes(&self) -> u32 {
        self.shared.frontend_mode.load(Ordering::Acquire)
    }
    fn publish_frontend_mode(&self){
        self.shared.frontend_mode.store(self.read_mode_bits(),Ordering::Release);
    }
    fn read_mode_bits(&self) -> u32 {
        let alt = term_get::<GhosttyTerminalScreen>(self.term, GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN)
            == Some(GHOSTTY_TERMINAL_SCREEN_ALTERNATE);
        let x10=self.mode(9);let normal=self.mode(1000);let button=self.mode(1002);let any=self.mode(1003);
        let flags = [
            self.mode(1),self.mode(66),self.mode(2004),alt,
            x10||normal,button,any,self.mode(1006),self.mode(1004),
            x10,self.mode(1005),self.mode(1015),self.mode(1016),
            self.mode(1007)&&alt&&!(x10||normal||button||any),
        ];
        flags
            .into_iter()
            .enumerate()
            .fold(0, |m, (i, v)| m | ((v as u32) << i))
    }
    pub unsafe fn snapshot(
        &mut self,
        cells: *mut MytermCell,
        capacity: usize,
        meta: *mut MytermSnapshot,
    ) -> usize {
        unsafe { self.snapshot_rows(cells, capacity, meta, ptr::null_mut(), true) }
    }
    pub(super) fn viewport_size(&self) -> Size {
        self.size
    }
    pub unsafe fn snapshot_rows(
        &mut self,
        cells: *mut MytermCell,
        capacity: usize,
        meta: *mut MytermSnapshot,
        damage: *mut u64,
        force: bool,
    ) -> usize {
        unsafe { self.snapshot_detail(cells, capacity, meta, damage, ptr::null_mut(), force) }
    }
    pub unsafe fn snapshot_detail(
        &mut self,
        cells: *mut MytermCell,
        capacity: usize,
        meta: *mut MytermSnapshot,
        damage: *mut u64,
        spans: *mut MytermDamageSpan,
        force: bool,
    ) -> usize {
        unsafe {self.snapshot_detail_images(cells,capacity,meta,damage,spans,force,0,ptr::null_mut())}
    }
    pub unsafe fn snapshot_detail_images(
        &mut self,cells:*mut MytermCell,capacity:usize,meta:*mut MytermSnapshot,
        damage:*mut u64,spans:*mut MytermDamageSpan,force:bool,previous_image:u64,image:*mut u64
    )->usize{
        unsafe { self.snapshot_detail_graphemes(cells,capacity,meta,damage,spans,force,previous_image,image,None) }
    }
    pub unsafe fn snapshot_detail_graphemes(
        &mut self,cells:*mut MytermCell,capacity:usize,meta:*mut MytermSnapshot,
        damage:*mut u64,spans:*mut MytermDamageSpan,force:bool,previous_image:u64,image:*mut u64,
        mut graphemes:Option<&mut Option<Box<MytermGraphemes>>>
    )->usize{
        if !image.is_null(){unsafe{image.write(0)};}
        let incremental = !damage.is_null();
        let exact = !spans.is_null() && incremental;
        let mut changed_spans = [MytermDamageSpan::default(); 256];
        let mut mask = [0u64; 4];
        let cols = self.size.cols;
        let rows = self.size.rows;
        let required = (cols * rows) as usize;
        let sb = term_get::<GhosttyTerminalScrollbar>(self.term, GHOSTTY_TERMINAL_DATA_SCROLLBAR)
            .unwrap_or(GhosttyTerminalScrollbar {
                total: rows as u64,
                offset: 0,
                len: rows as u64,
            });
        let history = sb.total.saturating_sub(sb.len);
        let offset = history.saturating_sub(sb.offset);
        let mut m = MytermSnapshot {
            cols,
            rows,
            history_size: history.min(u32::MAX as u64) as u32,
            display_offset: offset.min(u32::MAX as u64) as u32,
            mode: self.modes(),
            exited: self.shared.exited.load(Ordering::Acquire) as u32,
            exit_code: self.shared.exit_code.load(Ordering::Acquire),
            // Accounting includes both screens. Ghostty generation zero
            // proves the active storage is empty. Requesting image layers
            // then would yield revision zero and force full damage on every
            // text frame. Keep the conservative path on query failure.
            has_images: (self.image_bytes != 0 && self.last_image_generation != Some(0)) as u32,
            mouse_shape: term_get::<GhosttyMouseShape>(
                self.term,
                GHOSTTY_TERMINAL_DATA_MOUSE_SHAPE,
            )
            .unwrap_or(GHOSTTY_MOUSE_SHAPE_TEXT),
            ..Default::default()
        };
        let mut render_snapshot_ok=false;
        if !cells.is_null() && capacity >= required {
            let extended=graphemes.is_some();
            let mut long=[0u32;MAX_CLUSTER];
            if !self.visible {
                self.visible = true;
                self.tick_animation(false);
                self.shared.command.signal();
            }
            if self.update_render().is_ok() {
                // Text and graphics share a render snapshot, but graphics
                // placement mutations need not mark text rows dirty.
                // An explicit revision output also admits a full preview
                // borrow. Only incremental snapshots clean render dirty
                // state below; preparing a revision must not imply it.
                let prepared=if !image.is_null()&&m.has_images!=0 {
                    self.prepare_images()
                }else{None};
                let revision=prepared.unwrap_or(0);
                if !image.is_null(){unsafe{image.write(revision)};}
                let stable_images=revision!=0&&revision==previous_image;
                let r = self.render.as_mut().unwrap();
                render_snapshot_ok=r.generation==self.generation;
                if m.has_images==0&&r.image_key.take().is_some(){
                    // Release large image-placement high-water allocations
                    // once the graphics store is empty; small buffers are reused.
                    r.clear_placements();
                    r.placements_revision=0;r.image_complete=false;
                } else if prepared.is_some() && r.image_complete && r.placements.is_empty() {
                    // A complete empty iterator proves this displayed frame
                    // needs no paint locks, even while a synchronized write
                    // withholds its revision. Preserve backing pixels for scrollback.
                    m.has_images = 0;
                }
                let mut cursor: GhosttyRenderStateCursor = unsafe { std::mem::zeroed() };
                cursor.size = size_of::<GhosttyRenderStateCursor>();
                if unsafe {
                    ghostty_render_state_get(
                        r.state,
                        GHOSTTY_RENDER_STATE_DATA_CURSOR,
                        (&mut cursor as *mut GhosttyRenderStateCursor).cast(),
                    )
                } == GHOSTTY_SUCCESS
                    && cursor.visible
                    && cursor.viewport_has_value
                {
                    m.cursor_col =
                        (cursor.viewport_x as u32).saturating_sub(cursor.wide_tail as u32);
                    m.cursor_row = cursor.viewport_y as u32;
                    m.cursor_shape = match cursor.visual_style {
                        GHOSTTY_CURSOR_STYLE_BAR => 3,
                        GHOSTTY_CURSOR_STYLE_UNDERLINE => 2,
                        GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW => 4,
                        _ => 1,
                    };
                }
                let mut colors: GhosttyRenderStateColors = unsafe { std::mem::zeroed() };
                colors.size = size_of::<GhosttyRenderStateColors>();
                if unsafe {
                    ghostty_render_state_get(
                        r.state,
                        GHOSTTY_RENDER_STATE_DATA_COLORS,
                        (&mut colors as *mut GhosttyRenderStateColors).cast(),
                    )
                } != GHOSTTY_SUCCESS
                {
                    colors.foreground = rgb(0xffffff);
                    colors.background = rgb(0x000000);
                    colors.palette = std::array::from_fn(|i| rgb(default_color(i)));
                }
                m.default_bg = rgb32(colors.background);
                if colors.cursor_has_value {
                    m.cursor_color = crate::MYTERM_CURSOR_COLOR_EXPLICIT | rgb32(colors.cursor);
                }
                let blank = MytermCell {
                    fg: rgb32(colors.foreground),
                    bg: rgb32(colors.background),
                    flags: 128,
                    ..Default::default()
                };
                let dirty = out::<GhosttyRenderStateDirty>(|p| unsafe {
                    ghostty_render_state_get(r.state, GHOSTTY_RENDER_STATE_DATA_DIRTY, p)
                })
                .unwrap_or(GHOSTTY_RENDER_STATE_DIRTY_FULL);
                // OSC palette/default-color changes need not set row dirty bits.
                let colors_changed = incremental
                    && r.snapshot_colors.as_ref().is_none_or(|old| {
                        rgb32(old.foreground) != rgb32(colors.foreground)
                            || rgb32(old.background) != rgb32(colors.background)
                            || !same_palette(&old.palette, &colors.palette)
                    });
                let full = !incremental
                    || force
                    || colors_changed
                    || (m.has_images != 0 && !stable_images)
                    || dirty == GHOSTTY_RENDER_STATE_DIRTY_FULL;
                if (full || dirty == GHOSTTY_RENDER_STATE_DIRTY_PARTIAL)
                    && unsafe {
                        ghostty_render_state_get(
                            r.state,
                            GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
                            (&mut r.rows as *mut GhosttyRenderStateRowIterator).cast(),
                        )
                    } == GHOSTTY_SUCCESS
                {
                    // Geometry changes and full preview reset index ownership
                    // only once the row iterator is valid (not capacity queries).
                    if (force || !incremental) && let Some(store)=graphemes.as_deref_mut().and_then(Option::as_mut) {store.clear();}
                    let mut keys = CellKeys::default();
                    let mut next = 0usize;
                    loop {
                        let y = if full {
                            if next >= rows as usize
                                || !unsafe { ghostty_render_state_row_iterator_next(r.rows) }
                            {
                                break;
                            }
                            let y = next;
                            next += 1;
                            y
                        } else {
                            let mut y = 0u16;
                            if !unsafe {
                                ghostty_render_state_row_iterator_next_dirty(r.rows, &mut y)
                            } {
                                break;
                            }
                            y as usize
                        };
                        if y >= rows as usize {
                            break;
                        }
                        mask[y / 64] |= 1u64 << (y % 64);
                        let wrap = out::<GhosttyRow>(|p| unsafe {
                            ghostty_render_state_row_get(
                                r.rows,
                                GHOSTTY_RENDER_STATE_ROW_DATA_RAW,
                                p,
                            )
                        })
                        .and_then(|row| {
                            out::<bool>(|p| unsafe {
                                ghostty_row_get(row, GHOSTTY_ROW_DATA_WRAP, p)
                            })
                        })
                        .unwrap_or(false);
                        let compare = exact && !force && (m.has_images == 0 || revision!=0);
                        let mut change = RowDamage::new(cols as u16);
                        let mut emit = |x: usize, mut value: MytermCell, suffix:&[u32]| {
                            if wrap && x + 1 == cols as usize {
                                value.flags |= 256;
                            }
                            let index=y*cols as usize+x;
                            let dst = unsafe { cells.add(index) };
                            let mut suffix_changed=false;
                            if let Some(slot)=graphemes.as_deref_mut() {
                                if !suffix.is_empty() {
                                    value.flags|=OVERFLOW;
                                    suffix_changed=slot.get_or_insert_with(Default::default).set(index,suffix);
                                } else if slot.is_some() && incremental && !force && unsafe{dst.read()}.flags&OVERFLOW!=0 {
                                    if let Some(store)=slot.as_mut(){suffix_changed=store.set(index,&[]);}
                                }
                            }
                            if !compare || change.cell_with_suffix(x as u16, unsafe { dst.read() }, value,suffix_changed) {
                                unsafe { dst.write(value) };
                            }
                        };
                        let raw = out::<GhosttyCellsView>(|p| unsafe {
                            ghostty_render_state_row_get(
                                r.rows,
                                GHOSTTY_RENDER_STATE_ROW_DATA_CELLS_RAW,
                                p,
                            )
                        });
                        if let Some(raw) =
                            raw.filter(|v| !v.ptr.is_null() && v.len == cols as usize)
                        {
                            let row = unsafe { std::slice::from_raw_parts(raw.ptr, raw.len) };
                            let mut selected = false;
                            let mut blocked = false;
                            // Style IDs are page-local. Never reuse resolved colors across rows.
                            let mut resolved: Option<(GhosttyStyleId, MytermCell)> = None;
                            for (x, &cell) in row.iter().enumerate() {
                                if blocked || cell == 0 {
                                    emit(x, blank, &[]);
                                    continue;
                                }
                                let key = keys.lookup(cell);
                                let (value,n) = if let Some(v) = key.plain(&colors) {
                                    (v,0)
                                } else if key.flags == 128
                                    && let Some((id, base)) = resolved
                                    && id == key.style
                                {
                                    (MytermCell { ch: key.ch, ..base }, 0)
                                } else {
                                    if !selected {
                                        selected = unsafe {
                                            ghostty_render_state_row_get(
                                                r.rows,
                                                GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                                                (&mut r.cells as *mut GhosttyRenderStateRowCells)
                                                    .cast(),
                                            )
                                        } == GHOSTTY_SUCCESS;
                                        if !selected {
                                            blocked = true;
                                        }
                                    }
                                    if selected
                                        && unsafe {
                                            ghostty_render_state_row_cells_select(r.cells, x as u16)
                                        } == GHOSTTY_SUCCESS
                                    {
                                        let decoded = read_cell_full_extended(r, &colors, cell, extended.then_some(&mut long));
                                        // A concealed character must never seed a visible run.
                                        if key.flags == 128 && key.ch != 0 && decoded.0.ch == key.ch {
                                            resolved = Some((key.style, decoded.0));
                                        }
                                        decoded
                                    } else {
                                        (blank,0)
                                    }
                                };
                                emit(x, value, if n>3{&long[3..n]}else{&[]});
                            }
                        } else {
                            let mut available = unsafe {
                                ghostty_render_state_row_get(
                                    r.rows,
                                    GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                                    (&mut r.cells as *mut GhosttyRenderStateRowCells).cast(),
                                )
                            } == GHOSTTY_SUCCESS;
                            for x in 0..cols as usize {
                                if available {
                                    available =
                                        unsafe { ghostty_render_state_row_cells_next(r.cells) };
                                }
                                let (value,n)=if available {
                                    read_cell_extended(r,&colors,extended.then_some(&mut long))
                                }else{(blank,0)};
                                emit(x,value,if n>3{&long[3..n]}else{&[]});
                            }
                        }
                        if exact {
                            changed_spans[y] = if compare {
                                // Each cell was either unchanged in initialized storage
                                // or written by emit in one of the two complete row loops.
                                let row = unsafe {
                                    std::slice::from_raw_parts(cells.add(y * cols as usize), cols as usize)
                                };
                                change.finish(row)
                            } else {
                                MytermDamageSpan {
                                    first: 0,
                                    last: cols as u16,
                                }
                            };
                        }
                    }
                }
                if incremental {
                    r.snapshot_colors = Some(colors);
                    unsafe {
                        ghostty_render_state_clean(r.state);
                    }
                }
            } else {
                if let Some(store)=graphemes.as_deref_mut().and_then(Option::as_mut){store.clear();}
                let blank = MytermCell {
                    fg: 0xffffff,
                    bg: 0x000000,
                    flags: 128,
                    ..Default::default()
                };
                for i in 0..required {
                    unsafe { cells.add(i).write(blank) }
                }
                mask = [u64::MAX; 4];
                if exact {
                    changed_spans[..rows as usize].fill(MytermDamageSpan {
                        first: 0,
                        last: cols as u16,
                    });
                }
            }
        }
        if exact {
            unsafe {
                ptr::copy_nonoverlapping(changed_spans.as_ptr(), spans, 256);
            }
        }
        if incremental {
            unsafe {
                ptr::copy_nonoverlapping(mask.as_ptr(), damage, 4);
            }
        }
        if !meta.is_null() {
            let p=self.selection_projection();
            m.selection_state=p.state;m.selection_visible=if render_snapshot_ok{p.visible}else{0};m.selection_first=p.first;m.selection_last=p.last;
            if render_snapshot_ok{
                m.generation=self.generation;
                self.selection.note_presented(self.term,cols,rows,self.generation);
            }else{self.selection.invalidate_presented();}
            unsafe { meta.write(m) }
        };
        required
    }
    // The identity is exact (not a hash): ordered viewport placements,
    // image generations, storage, active screen and cell pixel geometry.
    // Cache the image list once per render generation, sharing it with paint.
    fn prepare_images(&mut self)->Option<u64>{
        let storage_generation=self.storage_generation()?;
        if storage_generation==0 || self.update_render().is_err(){return None;}
        let key=(storage_generation,term_get::<GhosttyTerminalScreen>(self.term,GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN),self.shared.cell_pixels());
        let r=self.render.as_mut().unwrap();
        if r.placements_revision!=r.generation||r.image_key!=Some(key){
            r.placements_next.clear();
            if r.images.is_null() && unsafe {ghostty_render_state_image_iterator_new(ptr::null(),&mut r.images)}!=GHOSTTY_SUCCESS{return None;}
            if unsafe {ghostty_render_state_get(r.state,GHOSTTY_RENDER_STATE_DATA_IMAGE_ITERATOR,(&mut r.images as *mut GhosttyRenderStateImageIterator).cast())}!=GHOSTTY_SUCCESS{return None;}
            let mut complete=true;
            let mut layers=LayerCounts::default();
            while unsafe{ghostty_render_state_image_iterator_next(r.images)}{
                if let Some(p)=read_placement(r.images){
                    if r.placements_next.len()>=MAX_PLACEMENTS{complete=false;break;}
                    layers.record(p.layer);
                    r.placements_next.push(p);
                }else{complete=false;}
            }
            r.placements_next.sort_unstable_by_key(|p|(p.layer,p.z,p.id));
            if r.image_key!=Some(key)||r.placements_next!=r.placements||complete!=r.image_complete{
                let previous=self.image_revision;
                self.image_revision=self.image_revision.wrapping_add(1).max(1);
                let mut damage=crate::MytermImageDamage{revision:self.image_revision,previous,kind:2,..Default::default()};
                // The old and new complete ordered vectors cover all
                // possible changed image pixels, including overlapping or
                // removed placements. Different screen/scale is full fallback.
                if complete&&r.image_complete&&r.image_key.is_some_and(|old|old.1==key.1&&old.2==key.2){
                    damage.kind=0;
                    let (cw,ch)=(i64::from(key.2.0),i64::from(key.2.1));
                    let (gw,gh)=(cw*i64::from(self.size.cols),ch*i64::from(self.size.rows));
                    for p in r.placements.iter().chain(&r.placements_next){
                        let x=i64::from(p.col)*cw+i64::from(p.offset_x);
                        let y=i64::from(p.row)*ch+i64::from(p.offset_y);
                        let (x0,y0,x1,y1)=(x.clamp(0,gw),y.clamp(0,gh),(x+i64::from(p.dest_w)).clamp(0,gw),(y+i64::from(p.dest_h)).clamp(0,gh));
                        if x0>=x1||y0>=y1{continue;}
                        if damage.kind==0{damage.kind=1;damage.x0=x0;damage.y0=y0;damage.x1=x1;damage.y1=y1;}
                        else{damage.x0=damage.x0.min(x0);damage.y0=damage.y0.min(y0);damage.x1=damage.x1.max(x1);damage.y1=damage.y1.max(y1);}
                    }
                }
                self.last_graphics_damage=damage;
            }
            std::mem::swap(&mut r.placements,&mut r.placements_next);
            r.placement_layers=layers.offsets();
            // Lowercase Kitty deletes can retire placements while keeping
            // reusable pixels. Finish damage accounting before reclaiming
            // scratch storage. Scrolling alone does not change the Kitty
            // storage generation and must not churn the viewport buffers.
            if complete && r.placements.is_empty() && r.generation == self.generation
                && r.image_key.is_some_and(|old| old.1 == key.1 && old.0 != key.0)
            {
                r.clear_placements();
            }
            r.image_key=Some(key);
            r.image_complete=complete;
            r.placements_revision=r.generation;
        }
        // Never certify a synchronized-output render that hasn't consumed the
        // current graphics storage state, nor an incomplete iterator.
        Some(if r.image_complete&&r.generation==self.generation&&key.1.is_some(){self.image_revision}else{0})
    }
    pub(super) fn image_damage(&self,previous:u64,revision:u64)->crate::MytermImageDamage{
        if revision!=0&&previous==revision{return crate::MytermImageDamage{revision,previous,..Default::default()};}
        if revision!=0&&previous!=0&&self.last_graphics_damage.previous==previous&&self.last_graphics_damage.revision==revision{return self.last_graphics_damage;}
        crate::MytermImageDamage{revision,previous,kind:2,..Default::default()}
    }
    pub fn visit_images(
        &mut self,layer:u32,callback:unsafe extern "C" fn(*mut c_void,*const MytermImage),userdata:*mut c_void,
    )->usize{
        self.visit_images_inner(layer,None,callback,userdata).unwrap_or(0)
    }
    pub fn visit_images_at(
        &mut self,layer:u32,revision:u64,callback:unsafe extern "C" fn(*mut c_void,*const MytermImage),userdata:*mut c_void,
    )->bool{
        self.visit_images_inner(layer,Some(revision),callback,userdata).is_some()
    }
    fn visit_images_inner(
        &mut self,layer:u32,expected:Option<u64>,callback:unsafe extern "C" fn(*mut c_void,*const MytermImage),userdata:*mut c_void,
    )->Option<usize>{
        if layer>2{return None;}
        let revision=self.prepare_images()?;
        if expected.is_some_and(|e|e==0||e!=revision){return None;}
        let storage=self.storage()?;
        let r=self.render.as_mut().unwrap();
        let mut n = 0;
        // prepare_images sorted by layer first and committed matching
        // bounds with the same vector. Visit only this layer's exact slice.
        let placements = &r.placements[r.placement_layers.range(layer as usize)];
        // Resolve each consecutive run once, only during this locked visit.
        // The key includes the animation frame generation. Each placement
        // still has its own crop, coordinates and callback in painter order.
        for run in placements.chunk_by(|a,b| a.id == b.id && a.generation == b.generation) {
            let p = &run[0];
            let image = unsafe { ghostty_kitty_graphics_image(storage, p.id) };
            if image.is_null() {
                if expected.is_some(){r.image_complete=false;return None;}
                continue;
            }
            let get = |key| -> Option<u32> {
                out(|v| unsafe { ghostty_kitty_graphics_image_get(image, key, v) })
            };
            let (Some(width), Some(height), Some(format)) = (
                get(GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_WIDTH),
                get(GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_HEIGHT),
                get(GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_FORMAT),
            ) else {
                if expected.is_some(){r.image_complete=false;return None;}
                continue;
            };
            let current = out::<u64>(|v| unsafe {
                ghostty_kitty_graphics_image_get(
                    image,
                    GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_GENERATION,
                    v,
                )
            });
            if current != Some(p.generation) {
                if expected.is_some(){r.image_complete=false;return None;}
                continue;
            }
            let Some(pixels) = out::<GhosttyString>(|v| unsafe {
                ghostty_kitty_graphics_image_get(image, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_PIXELS, v)
            }) else {
                if expected.is_some(){r.image_complete=false;return None;}
                continue;
            };
            let bpp = match format {
                0 => 3,
                1 => 4,
                3 => 2,
                4 => 1,
                _ => { if expected.is_some(){r.image_complete=false;return None;} continue; },
            };
            let pixel_bytes = (width as usize)
                .checked_mul(height as usize)
                .and_then(|v| v.checked_mul(bpp));
            if pixels.ptr.is_null()
                || pixel_bytes != Some(pixels.len)
                || pixels.len > IMAGE_BUDGET as usize
                || width > 8192
                || height > 8192
            {
                if expected.is_some(){r.image_complete=false;return None;}
                continue;
            }
            for p in run {
                if p.src_x.checked_add(p.src_w).is_none_or(|x| x > width)
                    || p.src_y.checked_add(p.src_h).is_none_or(|y| y > height)
                    || p.dest_w == 0
                    || p.dest_h == 0
                {
                    if expected.is_some(){r.image_complete=false;return None;}
                    continue;
                }
                let view = MytermImage {
                    pixels: pixels.ptr,
                    len: pixels.len,
                    width,
                    height,
                    format,
                    layer: p.layer,
                    z: p.z,
                    col: p.col,
                    row: p.row,
                    offset_x: p.offset_x,
                    offset_y: p.offset_y,
                    dest_w: p.dest_w,
                    dest_h: p.dest_h,
                    src_x: p.src_x,
                    src_y: p.src_y,
                    src_w: p.src_w,
                    src_h: p.src_h,
                };
                unsafe { callback(userdata, &view) };
                n += 1;
            }
        }
        Some(n)
    }
    fn observe_activity(&mut self) {
        let mut activity = 0;
        if unsafe { ghostty_terminal_compression_activity(self.term, &mut activity) }
            == GHOSTTY_SUCCESS
            && activity != self.activity
        {
            self.activity = activity;
            let rows =
                term_get::<usize>(self.term, GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS).unwrap_or(0);
            let previous = self.compression_due;
            if rows > 0 && self.compression_due.is_none() {
                self.compression_due = Some(Instant::now() + Duration::from_millis(300));
            } else if rows == 0 {
                self.compression_due = None;
            }
            // The worker already waits for an admitted deadline. Wake it only
            // when the deadline changes, including cancellation, not for each
            // PTY read or viewport access while that deadline is pending.
            if self.shared.exited.load(Ordering::Acquire) {
                if let Some(due) = self.compression_due {
                    super::retained_history::schedule(&self.shared, due);
                }
            } else if self.compression_due != previous {
                self.shared.command.signal();
            }
        }
    }
    // One native incremental step attempts at most one cold page. Never
    // run FULL compression under the shared viewport lock.
    fn compression_step(&mut self, now: Instant) -> bool {
        self.compression_due = None;
        let mut result = GHOSTTY_TERMINAL_COMPRESSION_RESULT_UNSUPPORTED;
        if unsafe {
            ghostty_terminal_compress(
                self.term,
                GHOSTTY_TERMINAL_COMPRESSION_MODE_INCREMENTAL,
                &mut result,
            )
        } == GHOSTTY_SUCCESS
            && result == GHOSTTY_TERMINAL_COMPRESSION_RESULT_PENDING
        {
            self.compression_due = Some(now + Duration::from_millis(10));
            true
        } else {
            false
        }
    }
    // The existing PTY worker is leaving permanently; an outstanding
    // compression deadline will otherwise never fire. Ignore the idle
    // delay for this final pass, but keep the same bounded native step.
    pub(super) fn finish_history_step(&mut self) -> bool {
        self.compression_due.is_some() && self.compression_step(Instant::now())
    }
    pub(super) fn retained_compression_deadline(&self) -> Option<Instant> {
        self.compression_due
    }
    // The shared retired-pane worker services only history, never animation
    // or render-hold events. It performs at most one native page step.
    pub(super) fn service_retained_compression(&mut self, now: Instant) -> Option<Instant> {
        if self.compression_due.is_some_and(|due| due <= now) {
            self.compression_step(now);
        }
        self.compression_due
    }
    pub fn run_timeouts(&mut self) {
        let now = Instant::now();
        let release = mutex(&self.shared.hold).is_some_and(|t| t <= now);
        if release {
            self.release_hold();
        }
        if self.compression_due.is_some_and(|t| t <= now) {
            self.compression_step(now);
        }
        if self.animation_due.is_some_and(|t| t <= now) {
            self.tick_animation(true);
        }
    }
    fn storage(&self) -> Option<GhosttyKittyGraphics> {
        term_get::<GhosttyKittyGraphics>(self.term, GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS)
            .filter(|p| !p.is_null())
    }
    fn storage_generation(&self) -> Option<u64> {
        self.storage()
            .and_then(|s| {
                out::<u64>(|v| unsafe {
                    ghostty_kitty_graphics_get(s, GHOSTTY_KITTY_GRAPHICS_DATA_GENERATION, v)
                })
            })
    }
    fn raw_memory(&self) -> Option<GhosttyTerminalMemoryUsage> {
        #[cfg(test)]
        self.full_memory_queries.set(self.full_memory_queries.get()+1);
        let mut m: GhosttyTerminalMemoryUsage = unsafe { std::mem::zeroed() };
        m.size = size_of::<GhosttyTerminalMemoryUsage>();
        (unsafe {
            ghostty_terminal_get(
                self.term,
                GHOSTTY_TERMINAL_DATA_MEMORY_USAGE,
                (&mut m as *mut GhosttyTerminalMemoryUsage).cast(),
            )
        } == GHOSTTY_SUCCESS)
            .then_some(m)
    }
    pub fn memory(&self) -> Option<MytermMemory> {
        let m = self.raw_memory()?;
        Some(MytermMemory {
            resident_bytes: m
                .primary_resident_bytes
                .saturating_add(m.alternate_resident_bytes),
            virtual_bytes: m
                .primary_virtual_bytes
                .saturating_add(m.alternate_virtual_bytes),
            compressed_bytes: m
                .primary_compressed_bytes
                .saturating_add(m.alternate_compressed_bytes),
            compressed_pages: m
                .primary_compressed_pages
                .saturating_add(m.alternate_compressed_pages),
            image_bytes: m
                .primary_image_bytes
                .saturating_add(m.alternate_image_bytes),
            compression_supported: m.compression_supported as u32,
        })
    }
    fn kitty_image_bytes(&self)->Option<u64>{
        out::<u64>(|v|unsafe{ghostty_terminal_kitty_image_bytes(self.term,v.cast())})
    }
    fn account_images(&mut self, force: bool) {
        let generation = self.storage_generation();
        let screen =
            term_get::<GhosttyTerminalScreen>(self.term, GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN);
        if !force && generation == self.last_image_generation && screen == self.last_image_screen {
            return;
        }
        self.last_image_generation = generation;
        self.last_image_screen = screen;
        if let Some(bytes) = self.kitty_image_bytes() {
            let previous = self.image_bytes;
            self.image_bytes = bytes;
            let total = if self.image_bytes >= previous {
                IMAGE_TOTAL
                    .fetch_add(self.image_bytes - previous, Ordering::AcqRel)
                    .saturating_add(self.image_bytes - previous)
            } else {
                IMAGE_TOTAL
                    .fetch_sub(previous - self.image_bytes, Ordering::AcqRel)
                    .saturating_sub(previous - self.image_bytes)
            };
            if total > GLOBAL_IMAGE_BUDGET
                && set(
                    self.term,
                    GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT,
                    &0u64,
                )
                .is_ok()
            {
                let _ = set(
                    self.term,
                    GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT,
                    &IMAGE_BUDGET,
                );
                IMAGE_TOTAL.fetch_sub(self.image_bytes, Ordering::AcqRel);
                self.image_bytes = 0;
                self.last_image_generation = self.storage_generation();
                self.dirty();
            }
        }
        self.tick_animation(false);
    }
    fn tick_animation(&mut self, notify: bool) {
        self.animation_due = None;
        if !self.visible {
            return;
        }
        let Some(storage) = self.storage() else {
            return;
        };
        let now_ms = self.started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let mut next_ms = 0;
        if unsafe { ghostty_kitty_graphics_animation_tick(storage, now_ms, &mut next_ms) }
            == GHOSTTY_SUCCESS
        {
            self.animation_due = Instant::now()
                .checked_add(Duration::from_millis(next_ms.saturating_sub(now_ms).max(1)));
            self.dirty();
            if notify {
                self.shared.signal_render();
            } else {
                self.shared.command.signal();
            }
        }
    }
}
impl Drop for Backend {
    fn drop(&mut self) {
        self.render = None;
        self.selection.clear();
        IMAGE_TOTAL.fetch_sub(self.image_bytes, Ordering::AcqRel);
        unsafe {
            ghostty_terminal_free(self.term);
        }
    }
}
#[cfg(test)]
fn read_cell(r: &Render, colors: &GhosttyRenderStateColors) -> MytermCell {
    read_cell_extended(r,colors,None).0
}
fn read_cell_extended(r:&Render,colors:&GhosttyRenderStateColors,long:Option<&mut [u32;MAX_CLUSTER]>)->(MytermCell,usize){
    let Some(raw) = r.cell::<GhosttyCell>(GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW) else {
        return read_cell_full_extended(r, colors, 0,long);
    };
    if let Some(cell)=cell_key(raw).plain(colors){(cell,0)}else{read_cell_full_extended(r,colors,raw,long)}
}
// Only the opaque cell's public properties are stable across rows.
// A zero flags field requires the full converter (clusters, background-only cells).
#[derive(Default, Clone, Copy)]
struct CellKey {
    ch: u32,
    flags: u16,
    style: GhosttyStyleId,
}
impl CellKey {
    fn plain(self, colors: &GhosttyRenderStateColors) -> Option<MytermCell> {
        (self.flags != 0 && self.style == 0).then(|| MytermCell {
            ch: self.ch, flags: self.flags.into(), fg: rgb32(colors.foreground),
            bg: rgb32(colors.background), combining: [0; 2],
        })
    }
}
struct CellKeys([(GhosttyCell, CellKey); 64]);
impl Default for CellKeys {
    fn default() -> Self { Self([(0, CellKey::default()); 64]) }
}
impl CellKeys {
    #[inline]
    fn lookup(&mut self, raw: GhosttyCell) -> CellKey {
        debug_assert_ne!(raw, 0);
        // Hash the opaque value, never interpret private bitfields.
        let slot = &mut self.0[(raw.wrapping_mul(0x9e3779b97f4a7c15) >> 58) as usize];
        if slot.0 != raw {
            *slot = (raw, cell_key(raw));
        }
        slot.1
    }
}
fn cell_key(raw: GhosttyCell) -> CellKey {
    if raw == 0 {
        return CellKey { flags: 128, ..Default::default() };
    }
    let mut tag: GhosttyCellContentTag = 0;
    let mut style: GhosttyStyleId = 0;
    let mut wide: GhosttyCellWide = 0;
    let mut code: u32 = 0;
    let keys = [
        GHOSTTY_CELL_DATA_CONTENT_TAG,
        GHOSTTY_CELL_DATA_STYLE_ID,
        GHOSTTY_CELL_DATA_WIDE,
        GHOSTTY_CELL_DATA_CODEPOINT,
    ];
    let mut values = [
        (&mut tag as *mut GhosttyCellContentTag).cast(),
        (&mut style as *mut GhosttyStyleId).cast(),
        (&mut wide as *mut GhosttyCellWide).cast(),
        (&mut code as *mut u32).cast(),
    ];
    let mut written = 0;
    if unsafe {
        ghostty_cell_get_multi(
            raw,
            keys.len(),
            keys.as_ptr(),
            values.as_mut_ptr(),
            &mut written,
        )
    } == GHOSTTY_SUCCESS
        && written == keys.len()
        && tag == GHOSTTY_CELL_CONTENT_CODEPOINT
    {
        let spacer = matches!(
            wide,
            GHOSTTY_CELL_WIDE_SPACER_TAIL | GHOSTTY_CELL_WIDE_SPACER_HEAD
        );
        return CellKey {
            ch: if spacer || code == 32 { 0 } else { code },
            style,
            flags: 128 | (((wide == GHOSTTY_CELL_WIDE_WIDE) as u16) << 4) | ((spacer as u16) << 5),
        };
    }
    CellKey::default()
}
#[cfg(test)]
fn read_cell_full(r: &Render, colors: &GhosttyRenderStateColors, raw: GhosttyCell) -> MytermCell {
    read_cell_full_extended(r,colors,raw,None).0
}
fn read_cell_full_extended(r:&Render,colors:&GhosttyRenderStateColors,raw:GhosttyCell,long:Option<&mut [u32;MAX_CLUSTER]>)->(MytermCell,usize){
    let wide =
        out::<GhosttyCellWide>(|p| unsafe { ghostty_cell_get(raw, GHOSTTY_CELL_DATA_WIDE, p) })
            .unwrap_or(GHOSTTY_CELL_WIDE_NARROW);
    let spacer = matches!(
        wide,
        GHOSTTY_CELL_WIDE_SPACER_TAIL | GHOSTTY_CELL_WIDE_SPACER_HEAD
    );
    let styled = r
        .cell::<bool>(GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_HAS_STYLING)
        .unwrap_or(false);
    let style: GhosttyStyle = if styled {
        r.cell(GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE)
            .unwrap_or_else(|| unsafe { std::mem::zeroed() })
    } else {
        unsafe { std::mem::zeroed() }
    };
    let flags = style.flags;
    let bold = flags & 1 != 0;
    let faint = flags & 4 != 0;
    let inverse = flags & 16 != 0;
    let invisible = flags & 32 != 0;
    let mut fg = r
        .cell::<GhosttyColorRgb>(GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR)
        .map(rgb32)
        .unwrap_or(rgb32(colors.foreground));
    if bold && !faint && style.fg_color.tag as u32 == GHOSTTY_STYLE_COLOR_PALETTE as u32 {
        let idx = unsafe { style.fg_color.value.palette };
        if idx < 8 {
            fg = rgb32(colors.palette[idx as usize + 8]);
        }
    }
    if faint {
        fg = dim(fg);
    }
    let own_bg = r.cell::<GhosttyColorRgb>(GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR);
    let mut bg = own_bg.map(rgb32).unwrap_or(rgb32(colors.background));
    if inverse {
        std::mem::swap(&mut fg, &mut bg);
    }
    let mut code = [0u32; 3];
    let mut n=0;
    if !spacer && !invisible {
        let mut buf = GhosttyCodepointBuffer {
            ptr: code.as_mut_ptr(),
            cap: code.len(),
            len: 0,
        };
        let status = unsafe {
            ghostty_render_state_row_cells_get(
                r.cells,
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_BUF,
                (&mut buf as *mut GhosttyCodepointBuffer).cast(),
            )
        };
        if status == GHOSTTY_OUT_OF_SPACE {
            if let Some(long)=long {
                // The pinned Ghostty bound is 65 including base. Fail visibly
                // if the dependency ABI/cap changes instead of showing a prefix.
                if buf.len<=long.len() && buf.len>3 {
                    let mut full=GhosttyCodepointBuffer{ptr:long.as_mut_ptr(),cap:long.len(),len:0};
                    if unsafe{ghostty_render_state_row_cells_get(r.cells,GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_BUF,(&mut full as *mut GhosttyCodepointBuffer).cast())}==GHOSTTY_SUCCESS && full.len==buf.len {
                        n=full.len;
                    }else{code=[0xfffd,0,0];}
                }else{code=[0xfffd,0,0];}
            }
        }else if status != GHOSTTY_SUCCESS {
            code = [0; 3];
        }
    }
    let style_flags = (bold as u32)
        | (((flags & 2 != 0) as u32) << 1)
        | (((flags & 0x700 != 0) as u32) << 2)
        | (((flags & 64 != 0) as u32) << 3)
        | (((wide == GHOSTTY_CELL_WIDE_WIDE) as u32) << 4)
        | ((spacer as u32) << 5)
        | ((faint as u32) << 6)
        | (((own_bg.is_none() && !inverse) as u32) << 7);
    (MytermCell {
        ch: if code[0] == 32 && code[1]==0 { 0 } else { code[0] },
        fg,
        bg,
        flags: style_flags,
        combining: [code[1], code[2]],
    },n)
}
#[repr(C)]
pub struct MytermImage {
    pub pixels: *const u8,
    pub len: usize,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub layer: u32,
    pub z: i32,
    pub col: i32,
    pub row: i32,
    pub offset_x: u32,
    pub offset_y: u32,
    pub dest_w: u32,
    pub dest_h: u32,
    pub src_x: u32,
    pub src_y: u32,
    pub src_w: u32,
    pub src_h: u32,
}
#[repr(C)]
pub struct MytermMemory {
    pub resident_bytes: u64,
    pub virtual_bytes: u64,
    pub compressed_bytes: u64,
    pub compressed_pages: u64,
    pub image_bytes: u64,
    pub compression_supported: u32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Placement {
    id: u32,
    generation: u64,
    layer: u32,
    z: i32,
    col: i32,
    row: i32,
    offset_x: u32,
    offset_y: u32,
    dest_w: u32,
    dest_h: u32,
    src_x: u32,
    src_y: u32,
    src_w: u32,
    src_h: u32,
}
fn image_get<T>(i: GhosttyRenderStateImageIterator, key: GhosttyRenderStateImageData) -> Option<T> {
    out(|p| unsafe { ghostty_render_state_image_get(i, key, p) })
}
fn read_placement(i: GhosttyRenderStateImageIterator) -> Option<Placement> {
    if image_get::<GhosttyImageProtocol>(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_PROTOCOL)?
        != GHOSTTY_IMAGE_PROTOCOL_KITTY
    {
        return None;
    }
    Some(Placement {
        id: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_ID)?,
        generation: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_GENERATION)?,
        layer: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_LAYER)?,
        z: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_Z)?,
        col: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_COL)?,
        row: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_ROW)?,
        offset_x: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_X)?,
        offset_y: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_Y)?,
        dest_w: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_WIDTH)?,
        dest_h: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_HEIGHT)?,
        src_x: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_X)?,
        src_y: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_Y)?,
        src_w: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_WIDTH)?,
        src_h: image_get(i, GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_HEIGHT)?,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn palette_comparison_checks_every_rgb_channel() {
        for seed in 0u32..32 {
            let palette: [GhosttyColorRgb; 256] = std::array::from_fn(|i| {
                let v = (i as u32).wrapping_mul(0x00a5_7b39)
                    ^ seed.wrapping_mul(0x001b_a479);
                rgb(v)
            });
            assert!(same_palette(&palette, &palette));
            let mut changed = palette;
            for i in 0..palette.len() {
                for bit in 0..24 {
                    changed[i] = rgb(rgb32(palette[i]) ^ (1 << bit));
                    assert_eq!(
                        same_palette(&palette, &changed),
                        palette.iter().zip(&changed).all(|(a, b)| rgb32(*a) == rgb32(*b))
                    );
                    assert!(!same_palette(&palette, &changed));
                    changed[i] = palette[i];
                }
            }
            assert!(same_palette(&palette, &changed));
        }
    }
    #[test]
    fn retiring_pty_preserves_pixel_intent_on_both_sides_of_queue_close() {
        let size = Size::new(8, 4).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        let session = crate::MytermSession {
            terminal: Arc::new(std::sync::Mutex::new(Backend::new(size, 32, shared.clone()).unwrap())),
            shared: shared.clone(), worker: None, shell_pid: 0,
            clipboard_pty_verified: false, close_identity: None,
        };
        let ptr = (&session as *const crate::MytermSession).cast_mut();
        let native = || {
            let b = mutex(&session.terminal);
            (
                term_get::<u32>(b.term, GHOSTTY_TERMINAL_DATA_WIDTH_PX).unwrap(),
                term_get::<u32>(b.term, GHOSTTY_TERMINAL_DATA_HEIGHT_PX).unwrap(),
                b.viewport_size(),
                b.generation,
            )
        };
        assert_eq!((native().0, native().1), (64, 64));
        // A real accepted command may be pending when the shell exits.
        assert_eq!(unsafe { crate::myterm_set_cell_size(ptr, 10, 20) }, 1);
        assert!(mutex(&shared.commands).pixels_changed);
        assert_eq!((native().0, native().1), (64, 64));
        crate::close_worker_render(&shared, &session.terminal);
        assert!(mutex(&shared.commands).closed);
        assert!(!shared.exited.load(Ordering::Acquire));
        let first = native();
        assert_eq!((first.0, first.1, first.2.cols, first.2.rows), (80, 80, 8, 4));
        // The interval between queue closure and exit publication also
        // admits new pixel intent synchronously on the retained backend.
        assert_eq!(unsafe { crate::myterm_set_cell_size(ptr, 12, 24) }, 1);
        let second = native();
        assert_eq!((second.0, second.1, second.2.cols, second.2.rows), (96, 96, 8, 4));
        assert_ne!(first.3, second.3);
        // Exact current pixels are a no-op, not another native reflow.
        mutex(&session.terminal).refresh_cell_pixels().unwrap();
        assert_eq!(native().3, second.3);
        crate::publish_exit(&shared, None);
        assert_eq!(unsafe { crate::myterm_set_cell_size(ptr, 14, 28) }, 1);
        assert_eq!((native().0, native().1), (112, 112));
        // A logically retired pane must not accept a pixel mutation.
        shared.stop.store(true, Ordering::Release);
        let retired = native();
        assert_eq!(unsafe { crate::myterm_set_cell_size(ptr, 16, 32) }, 0);
        assert_eq!((native().0, native().1, native().3), (retired.0, retired.1, retired.3));
        assert_eq!(shared.cell_pixels(), (14, 28));
    }
    fn backend() -> Backend {
        let size = Size::new(80, 25).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        Backend::new(size, 2000, shared).unwrap()
    }
    // Independent pre-change oracle for exact raw bytes, including C1
    // ST as a UTF-8 continuation and ESC at a chunk boundary.
    fn scalar_output_markers(bytes: &[u8], previous_escape: bool) -> (bool, bool, bool) {
        let mut command_finished=previous_escape&&bytes.first()==Some(&b'\\');
        let mut reset_seen=previous_escape&&bytes.first()==Some(&b'c');
        for (i,&v) in bytes.iter().enumerate(){
            if v==0x9c{command_finished=true;}
            else if v==0x1b {match bytes.get(i+1){
                Some(b'\\')=>command_finished=true,Some(b'c')=>reset_seen=true,_=>{}
            }}
            if command_finished&&reset_seen{break;}
        }
        (command_finished, reset_seen, bytes.last() == Some(&0x1b))
    }
    #[test]
    fn fast_output_markers_match_scalar_and_split_state() {
        const ALPHABET: [u8; 7] = [0x1b, 0x9c, b'\\', b'c', b'x', 0xc2, 0];
        for len in 0..=5u32 {
            for mut pattern in 0..ALPHABET.len().pow(len) {
                let mut data = [0; 5];
                for v in &mut data[..len as usize] {
                    *v=ALPHABET[pattern%ALPHABET.len()];
                    pattern/=ALPHABET.len();
                }
                let data=&data[..len as usize];
                for prior in [false,true] {
                    assert_eq!(output_markers(data,prior),scalar_output_markers(data,prior));
                    for split in 0..=data.len() {
                        let fast=output_markers(&data[..split],prior);
                        let old=scalar_output_markers(&data[..split],prior);
                        assert_eq!(fast,old);
                        assert_eq!(output_markers(&data[split..],fast.2),scalar_output_markers(&data[split..],old.2));
                    }
                }
            }
        }
    }
    #[test]
    #[ignore = "Explicit synthetic performance qualification only"]
    fn benchmark_fast_output_markers() {
        use std::hint::black_box;
        let plain = vec![b'x'; 16 * 1024];
        let mut sparse = plain.clone();
        for i in (0..sparse.len()).step_by(128) { sparse[i]=0x1b; sparse[i+1]=b'['; }
        let dense = [0x1b,b'[',b'0',b'm'].repeat(4096);
        let c1 = [0xc2,0x9c,b'x',b' '].repeat(4096);
        for (name, data) in [("plain",plain),("sparse ANSI",sparse),("dense ANSI",dense),("C1",c1)] {
            assert_eq!(output_markers(&data,false),scalar_output_markers(&data,false));
            let mut times=[Vec::new(),Vec::new()];
            let cases: [fn(&[u8],bool)->(bool,bool,bool);2] = [scalar_output_markers,output_markers];
            for trial in 0..7 {
                for j in 0..2 {
                    let method=(j+trial)%2;
                    let start=Instant::now();
                    for _ in 0..1024 { black_box(cases[method](black_box(&data),black_box(false))); }
                    times[method].push(start.elapsed());
                }
            }
            for v in &mut times { v.sort_unstable(); }
            eprintln!("{name} scalar={:?} fast={:?}",times[0][3],times[1][3]);
        }
    }
    #[test]
    fn synchronized_completed_boundaries_survive_same_read_without_hidden_render() {
        let mut b=backend();
        let mut cells=vec![MytermCell::default();80*25];
        let snap=|b:&mut Backend,cells:&mut Vec<MytermCell>,force| {
            let mut m=MytermSnapshot::default();
            let mut damage=[0u64;4];
            let mut spans=[MytermDamageSpan::default();256];
            assert_eq!(unsafe{b.snapshot_detail(cells.as_mut_ptr(),cells.len(),&mut m,
                damage.as_mut_ptr(),spans.as_mut_ptr(),force)},cells.len());
            (m,spans)
        };
        let ready=|b:&Backend| {
            let mut fd=libc::pollfd{fd:b.shared.ready.fd(),events:libc::POLLIN,revents:0};
            (unsafe{libc::poll(&mut fd,1,0)})==1
        };
        b.write(b"\x1b[1;1H0\x1b[2;1H0");
        snap(&mut b,&mut cells,true);
        let state=b.render.as_ref().unwrap().state;
        b.shared.drain_ready();
        assert!(!b.write(b"\x1b[?2026h\x1b[1;1HA\x1b[?2026l\x1b[?2026h\x1b[2;1HB\x1b[?2026l\x1b[?2026h\x1b[1;1HP"));
        assert!(ready(&b));
        assert_eq!(b.render.as_ref().unwrap().state,state);
        assert!(mutex(&b.shared.hold).is_some());
        assert_ne!(b.render.as_ref().unwrap().generation,b.generation);
        let (m,spans)=snap(&mut b,&mut cells,false);
        // Two completed frames' changes must accumulate, but not the P
        // belonging to the next still-held frame.
        assert_eq!((cells[0].ch,cells[80].ch),(u32::from(b'A'),u32::from(b'B')));
        assert!(spans[0].first<spans[0].last&&spans[1].first<spans[1].last);
        assert_eq!(m.generation,0);
        assert!(b.write(b"\x1b[?2026l"));
        let (m,_)=snap(&mut b,&mut cells,false);
        assert_eq!(cells[0].ch,u32::from(b'P'));
        assert_eq!(m.generation,b.generation);

        b.shared.set_render_interest(false);
        b.release_render();
        b.shared.drain_ready();
        assert!(!b.write(b"\x1b[?2026h\x1b[1;1HX\x1b[?2026l\x1b[?2026h\x1b[1;1HY"));
        assert!(b.render.is_none()&&!ready(&b));
        assert!(b.write(b"\x1b[?2026l"));
        assert!(b.render.is_none()&&!ready(&b));
        b.shared.set_render_interest(true);
        assert!(ready(&b));
        let (m,_)=snap(&mut b,&mut cells,true);
        assert_eq!(cells[0].ch,u32::from(b'Y'));
        assert_eq!(m.generation,b.generation);
        assert!(WRITE_BOUNDARY.with(|slot|slot.get().is_none()));
    }
    #[test]
    fn synchronized_failed_boundary_repair_waits_without_reallocating_or_reading() {
        let mut b=backend();
        let mut cells=vec![MytermCell::default();80*25];
        b.write(b"A");
        unsafe { b.snapshot(cells.as_mut_ptr(),cells.len(),ptr::null_mut()) };
        assert!(!b.write(b"\x1b[?2026hB"));
        // Inject only the failure receipt; use the real replacement and
        // native update paths. No deliberately failed allocation in CI.
        b.render.as_mut().unwrap().boundary_state=BoundaryState::Failed;
        assert!(!b.write(b"C"));
        let r=b.render.as_ref().unwrap();
        assert_eq!(r.boundary_state,BoundaryState::AwaitingCapture);
        let replacement=r.state;
        assert!(b.update_render().is_err());
        assert!(!b.write(b"D"));
        assert_eq!(b.render.as_ref().unwrap().state,replacement);
        assert_eq!(b.render.as_ref().unwrap().boundary_state,BoundaryState::AwaitingCapture);
        assert!(b.update_render().is_err());
        assert!(b.write(b"\x1b[?2026l"));
        unsafe { b.snapshot(cells.as_mut_ptr(),cells.len(),ptr::null_mut()) };
        assert_eq!((cells[0].ch,cells[3].ch),(u32::from(b'A'),u32::from(b'D')));
        assert_eq!(b.render.as_ref().unwrap().state,replacement);
        assert_eq!(b.render.as_ref().unwrap().boundary_state,BoundaryState::Ready);
    }
    #[test]
    fn native_osc_title_does_not_corrupt_utf8_at_bounded_prefix(){
        let mut b=backend();
        let title="x".repeat(253);
        b.write(format!("\x1b]2;{title}😀\x07").as_bytes());
        {
            let mailbox=mutex(&b.shared.title);
            assert!(mailbox.changed);
            assert_eq!(mailbox.value,title,"bounded valid OSC title produced a partial scalar replacement");
        }
        // A whole 4-byte scalar at the edge must survive; title control
        // filtering and same-value edge suppression remain in force.
        let title=format!("{}😀","y".repeat(252));
        {mutex(&b.shared.title).changed=false;}
        b.write(format!("\x1b]2;{title}\x07").as_bytes());
        {let m=mutex(&b.shared.title);assert!(m.changed);assert_eq!(m.value,title);}
        {mutex(&b.shared.title).changed=false;}
        b.write(format!("\x1b]2;{title}\x07").as_bytes());
        assert!(!mutex(&b.shared.title).changed);
    }

    #[test]
    fn native_osc_notice_does_not_corrupt_utf8_at_bounded_prefix(){
        let mut b=backend();
        let title="x".repeat(253);
        b.write(format!("\x1b]777;notify;{title}😀;message\x07").as_bytes());
        {
            let mut notices=mutex(&b.shared.notices);
            assert_eq!(notices.pending.len(),1);
            let n=notices.pending.pop_front().unwrap();
            assert_eq!(n.kind,1);
            assert_eq!(n.body,"message");
            assert_eq!(n.title,title,"bounded valid OSC notice produced a partial scalar replacement");
        }
        let full=format!("{}😀","y".repeat(252));
        b.write(format!("\x1b]777;notify;{full};whole scalar\x07").as_bytes());
        let mut notices=mutex(&b.shared.notices);
        let n=notices.pending.pop_front().unwrap();
        assert_eq!(n.title,full);assert_eq!(n.body,"whole scalar");
    }

    #[test]
    fn native_notice_callback_body_does_not_corrupt_utf8_at_bounded_prefix(){
        // OSC 9/777 parsers have a separate 2048-byte capture cap; exercise
        // the same desktop callback with an owned synthetic long body.
        let b=backend();
        let body="b".repeat(2045);
        let raw=format!("{body}😀");
        let notice=GhosttyTerminalDesktopNotification{
            title:GhosttyString{ptr:b"title".as_ptr(),len:5},
            body:GhosttyString{ptr:raw.as_ptr(),len:raw.len()},
        };
        unsafe{desktop_notice(b.term,Arc::as_ptr(&b.shared).cast_mut().cast(),&notice);}
        let mut notices=mutex(&b.shared.notices);
        let n=notices.pending.pop_front().unwrap();
        assert_eq!(n.kind,1);assert_eq!(n.title,"title");
        assert_eq!(n.body,body,"bounded valid callback body produced a partial scalar replacement");
    }

    #[test]
    fn notice_utf8_caps_preserve_true_malformed_text_and_filter_policy(){
        let clean=|bytes:&[u8],max|unsafe{notification_text(
            GhosttyString{ptr:bytes.as_ptr(),len:bytes.len()},max)};
        for cap in [256,2048]{
            let prefix="a".repeat(cap-3);
            let valid=format!("{prefix}😀");
            assert_eq!(clean(valid.as_bytes(),cap),prefix);
            let full=format!("{}😀","a".repeat(cap-4));
            assert_eq!(clean(full.as_bytes(),cap),full);
        }
        // 1/2/3-byte prefixes of valid multibyte scalars are omitted only
        // when the source is known to extend beyond the byte cap.
        for (value,caps) in [("é",&[1usize][..]),("€",&[1,2][..]),("😀",&[1,2,3][..])]{
            for &cap in caps {assert_eq!(clean(value.as_bytes(),cap),"");}
        }
        assert_eq!(clean(b"abc\xf0\x9f\x92",6),"abc�");
        assert_eq!(clean(b"abc\xffdef",7),"abc�d"); // replacement may fill earlier
        assert_eq!(clean(b"a\0\0\xffzTAIL",5),"a�z");
        assert_eq!(clean(b"\0\xf0\x80Z",3),"�"); // invalid prefix is not a split valid scalar
        assert_eq!(clean(b"\xff\0\0x\xf0\x9f\x98\x80",7),"�x");
        assert_eq!(clean("a\u{202e}b\u{2066}c\n\t\u{0001}d".as_bytes(),32),"abc\n\td");
    }

    #[test]
    fn real_color_scheme_version_title_and_reset_callbacks(){
        let mut b=backend();
        b.write(b"\x1b[?996n");let reply:Vec<_>=mutex(&b.shared.commands).input.drain(..).collect();
        assert_eq!(reply,b"\x1b[?997;1n");
        b.write(b"\x1b]11;#ffffff\x07\x1b[?996n");let reply:Vec<_>=mutex(&b.shared.commands).input.drain(..).collect();
        assert_eq!(reply,b"\x1b[?997;2n");
        b.write(b"\x1b[>q");let reply:Vec<_>=mutex(&b.shared.commands).input.drain(..).collect();
        assert!(String::from_utf8_lossy(&reply).contains(concat!("MyTerm ",env!("CARGO_PKG_VERSION"))));
        b.write(b"\x1b]2;active title\x07");
        {let mut title=mutex(&b.shared.title);assert!(title.changed);assert_eq!(title.value,"active title");title.changed=false;}
        b.write(b"\x1b]2;active title\x07");assert!(!mutex(&b.shared.title).changed);
        b.write(b"\x1b");b.write(b"c");let title=mutex(&b.shared.title);assert!(title.changed&&title.value.is_empty());
    }
    #[test]
    fn osc52_replacements_reuse_storage_and_advance_serial() {
        let mut b = backend();
        b.write(b"\x1b]52;c;YWJj\x07");
        let state = |b: &Backend| {
            let pending = mutex(&b.shared.clipboard);
            let item = pending[0].as_ref().unwrap();
            (item.bytes.as_ptr(), item.serial)
        };
        let (mut ptr, mut serial) = state(&b);
        let mut replacements = 0;
        for _ in 0..256 {
            for (msg, expected) in [
                (b"\x1b]52;c;ZGVm\x07", &b"def"[..]),
                (b"\x1b]52;c;YQ==\x07", &b"a"[..]),
                (b"\x1b]52;c;w6k=\x07", "é".as_bytes()),
                (b"\x1b]52;c;YWJj\x07", &b"abc"[..]),
            ] {
                b.write(msg);
                let (next, id) = state(&b);
                assert!(id > serial);
                assert_eq!(mutex(&b.shared.clipboard)[0].as_ref().unwrap().bytes, expected);
                replacements += usize::from(next != ptr);
                (ptr, serial) = (next, id);
            }
        }
        assert_eq!(mutex(&b.shared.clipboard)[0].as_ref().unwrap().bytes, b"abc");
        assert_eq!(replacements, 0);

        // A small replacement must release a large unread paste.
        let large = base64(&[b'x'; 8192]);
        b.write(format!("\x1b]52;c;{large}\x07").as_bytes());
        assert_eq!(mutex(&b.shared.clipboard)[0].as_ref().unwrap().bytes.len(), 8192);
        b.write(b"\x1b]52;c;YQ==\x07");
        let pending = mutex(&b.shared.clipboard);
        let item = pending[0].as_ref().unwrap();
        assert_eq!(item.bytes, b"a");
        assert!(item.bytes.capacity() <= 4096);
    }
    #[test]
    fn osc52_primary_support_applies_to_first_write() {
        for primary in [false, true] {
            let size = Size::new(80, 25).unwrap();
            let shared = Arc::new(Shared::with_primary(size, primary).unwrap());
            let mut b = Backend::new(size, 0, shared.clone()).unwrap();
            b.write(b"\x1b]52;p;cHJpbWFyeQ==\x07");
            let pending = mutex(&shared.clipboard);
            assert!(pending[0].is_none());
            assert_eq!(pending[1].as_ref().map(|item| item.bytes.as_slice()),
                       primary.then_some(&b"primary"[..]));
        }
    }
    #[test]
    fn osc52_clipboard_write_clear_invalid_and_read_privacy(){
        let mut b=backend();
        b.write(b"\x1b]52;c;w6");
        assert!(mutex(&b.shared.clipboard)[0].is_none());
        b.write(b"k=\x07");
        assert_eq!(mutex(&b.shared.clipboard)[0].take().unwrap().bytes,"é".as_bytes());
        // NUL is a valid text byte; payload and delimiters may split.
        b.write(b"\x1b]52;c;YQBi\x1b");b.write(b"\\");
        assert_eq!(mutex(&b.shared.clipboard)[0].take().unwrap().bytes,b"a\0b");
        b.write(b"\x1b]52;p;cHJpbWFyeQ==\x07");
        assert!(mutex(&b.shared.clipboard)[1].is_none());
        b.shared.clipboard_primary.store(true,Ordering::Release);
        b.write(b"\x1b]52;p;cHJpbWFyeQ==\x07");
        assert_eq!(mutex(&b.shared.clipboard)[1].take().unwrap().bytes,b"primary");
        b.write(b"\x1b]52;c;a2VlcA==\x07");
        b.write(b"\x1b]52;c;!!!!\x07");
        assert_eq!(mutex(&b.shared.clipboard)[0].as_ref().unwrap().bytes,b"keep");
        b.write(b"\x1b]52;c;?\x07");
        assert_eq!(mutex(&b.shared.clipboard)[0].as_ref().unwrap().bytes,b"keep");
        b.write(b"\x1b]52;c;\x07");
        assert!(mutex(&b.shared.clipboard)[0].take().unwrap().bytes.is_empty());
    }
    #[test]
    fn unicode_width_default_and_application_mode_negotiation() {
        let mut b=backend();
        let mut cells=vec![MytermCell::default();80*25];
        let mut store=None;
        let mut m=MytermSnapshot::default();
        let snap=|b:&mut Backend,cells:&mut Vec<MytermCell>,store:&mut Option<Box<MytermGraphemes>>,m:&mut MytermSnapshot|{
            unsafe{b.snapshot_detail_graphemes(cells.as_mut_ptr(),cells.len(),m,
                ptr::null_mut(),ptr::null_mut(),true,0,ptr::null_mut(),Some(store));}
        };
        let emoji="👩🏽‍💻";
        let family="👨‍👩‍👧‍👦";
        let assert_width=|b:&mut Backend,cells:&mut Vec<MytermCell>,store:&mut Option<Box<MytermGraphemes>>,
                          m:&mut MytermSnapshot,unicode:bool|{
            assert_eq!(b.mode(2027),unicode);
            b.write(format!("\x1b[2J\x1b[H{emoji}|").as_bytes());
            snap(b,cells,store,m);
            let delimiter=if unicode {2}else{6};
            assert_eq!(cells[delimiter].ch,b'|' as u32);
            assert_eq!(m.cursor_col,delimiter as u32+1);
            assert_ne!(cells[0].flags&16,0);assert_ne!(cells[1].flags&32,0);
            if unicode {
                assert_ne!(cells[0].flags&OVERFLOW,0);
                let mut n=0;
                let p=unsafe{crate::grapheme_view::myterm_graphemes_suffix(
                    store.as_deref().map_or(ptr::null(),|s|s as *const _),0,&mut n)};
                assert_eq!(n,1);assert_eq!(unsafe{*p},0x1f4bb);
            }else{assert_eq!(cells[0].flags&OVERFLOW,0);}
            // Select from wide tail through delimiter: the full negotiated
            // cluster (or all legacy cells) is copied, not just inline prefix.
            assert!(b.selection_apply(SelectOp::Start(1,0)));
            assert!(b.selection_apply(SelectOp::Extend(delimiter as u32,false)));
            assert_eq!(b.selection_copy().unwrap(),format!("{emoji}|").as_bytes());
            assert!(b.selection_apply(SelectOp::Clear));
            b.write(b"\x1b[2J\x1b[H");
            b.write("A界|".as_bytes());snap(b,cells,store,m);
            assert_eq!(cells[0].ch,b'A' as u32);
            assert_eq!(cells[1].ch,'界' as u32);
            assert_ne!(cells[1].flags&16,0);assert_ne!(cells[2].flags&32,0);
            assert_eq!(cells[3].ch,b'|' as u32);
            assert!(store.as_ref().is_none_or(|s|s.is_empty()));
        };
        // App default Unicode, explicit legacy override, re-enable, then
        // RIS restores configured default even after a legacy-mode app.
        assert_width(&mut b,&mut cells,&mut store,&mut m,true);
        b.write(b"\x1b[?2027l");
        assert_width(&mut b,&mut cells,&mut store,&mut m,false);
        b.write(b"\x1b[?2027h");
        assert_width(&mut b,&mut cells,&mut store,&mut m,true);
        b.write(b"\x1b[?2027l\x1bc");
        assert_width(&mut b,&mut cells,&mut store,&mut m,true);
        b.write(format!("\x1b[2J\x1b[H{family}|🇦🇺|1️⃣|").as_bytes());
        snap(&mut b,&mut cells,&mut store,&mut m);
        for index in [0,3,6] {
            assert_ne!(cells[index].flags&16,0);
            assert_ne!(cells[index+1].flags&32,0);
            assert_eq!(cells[index+2].ch,b'|' as u32);
        }
        assert_ne!(cells[0].flags&OVERFLOW,0);
        assert_eq!(cells[6].combining,[0xfe0f,0x20e3]);
    }
    #[test]
    fn full_graphemes_sparse_damage_and_preview_lifetime() {
        use crate::grapheme_view::with_store;
        let mut b=backend();
        let mut cells=vec![MytermCell::default();80*25];
        let mut store=None;
        let mut m=MytermSnapshot::default();
        let mut damage=[0u64;4];
        let mut spans=[MytermDamageSpan::default();256];
        let snap=|b:&mut Backend,cells:&mut Vec<MytermCell>,store:&mut Option<Box<MytermGraphemes>>,
                  m:&mut MytermSnapshot,damage:&mut [u64;4],spans:&mut [MytermDamageSpan;256],force|{
            unsafe{ b.snapshot_detail_graphemes(cells.as_mut_ptr(),cells.len(),m,damage.as_mut_ptr(),
                 spans.as_mut_ptr(),force,0,ptr::null_mut(),Some(store)); }
        };
        let suffix=|store:&Option<Box<MytermGraphemes>>,index|{
            let mut len=0;
            let p=unsafe{crate::grapheme_view::myterm_graphemes_suffix(
                store.as_deref().map_or(ptr::null(),|s|s as *const _),index,&mut len)};
            if len==0{Vec::new()}else{unsafe{std::slice::from_raw_parts(p,len)}.to_vec()}
        };
        let full_text=|cells:&[MytermCell],store:&Option<Box<MytermGraphemes>>|{
            let mut text=String::new();
            for (i,c) in cells.iter().enumerate(){
                if c.flags&32!=0{continue;}
                for cp in std::iter::once(if c.ch==0{32}else{c.ch}).chain(c.combining.into_iter().filter(|cp|*cp!=0)).chain(suffix(store,i)){
                    text.push(char::from_u32(cp).unwrap());
                }
            }
            text
        };
        assert_eq!(size_of::<MytermCell>(),24);
        b.write(b"ordinary");
        snap(&mut b,&mut cells,&mut store,&mut m,&mut damage,&mut spans,true);
        assert!(store.is_none());
        let long="a\u{301}\u{327}\u{308}";
        let changed="a\u{301}\u{327}\u{304}";
        b.write(format!("\x1b[2J\x1b[H{long}|界|👩🏽‍💻|👨‍👩‍👧‍👦|🇦🇺|1️⃣|").as_bytes());
        snap(&mut b,&mut cells,&mut store,&mut m,&mut damage,&mut spans,false);
        assert_eq!(cells[0].flags&OVERFLOW,OVERFLOW);
        assert_eq!(suffix(&store,0),vec![0x308]);
        let text=full_text(&cells,&store);
        // Unicode mode retains emoji presentation and grapheme suffixes.
        for expected in [long,"|界|","👩🏽‍💻","👨‍👩‍👧‍👦","🇦🇺","1️⃣"]{
            assert!(text.contains(expected),"missing {expected:?} in {text:?}");
        }
        assert_eq!(cells[1].ch,b'|' as u32);
        assert_ne!(cells[2].flags&16,0);assert_ne!(cells[3].flags&32,0);
        assert!(b.selection_apply(SelectOp::Start(0,0)));
        assert!(b.selection_apply(SelectOp::Extend(1,false)));
        assert_eq!(b.selection_copy().unwrap(),format!("{long}|").as_bytes());
        assert!(b.selection_apply(SelectOp::Clear));
        let before=cells[0];
        b.write(format!("\x1b[H{changed}").as_bytes());
        snap(&mut b,&mut cells,&mut store,&mut m,&mut damage,&mut spans,false);
        assert_eq!(before,cells[0],"inline prefix identical");
        assert_eq!(suffix(&store,0),vec![0x304]);
        assert_eq!(spans[0].first,0);assert!(spans[0].last>=1);
        snap(&mut b,&mut cells,&mut store,&mut m,&mut damage,&mut spans,false);
        assert_eq!(spans[0],MytermDamageSpan::default());
        // Full preview never aliases the live store or consumes incremental damage.
        let mut preview=vec![MytermCell::default();cells.len()];
        let mut preview_store=None;
        unsafe{b.snapshot_detail_graphemes(preview.as_mut_ptr(),preview.len(),ptr::null_mut(),
            ptr::null_mut(),ptr::null_mut(),true,0,ptr::null_mut(),Some(&mut preview_store));}
        assert_eq!(preview,cells);
        assert_eq!(full_text(&preview,&preview_store),full_text(&cells,&store));
        b.write(b"\x1b[Ha");
        snap(&mut b,&mut cells,&mut store,&mut m,&mut damage,&mut spans,false);
        assert_eq!(cells[0].flags&OVERFLOW,0);assert!(suffix(&store,0).is_empty());
        assert_eq!(spans[0].first,0);assert!(spans[0].last>=1);
        assert_eq!(suffix(&preview_store,0),vec![0x304]);
        b.write(format!("\x1b[2J\x1b[H{long}\r\n").as_bytes());
        for _ in 0..26 {b.write(b"row\r\n");}
        snap(&mut b,&mut cells,&mut store,&mut m,&mut damage,&mut spans,false);
        assert!(!full_text(&cells,&store).contains(long));
        b.scroll(Some(10));
        snap(&mut b,&mut cells,&mut store,&mut m,&mut damage,&mut spans,false);
        assert!(full_text(&cells,&store).contains(long));
        b.scroll(None);
        b.resize(Size::new(40,15).unwrap()).unwrap();cells.resize(40*15,MytermCell::default());
        snap(&mut b,&mut cells,&mut store,&mut m,&mut damage,&mut spans,true);
        assert!(!full_text(&cells,&store).contains(long));
        assert!(store.as_ref().is_none_or(|s|s.is_empty()));
        let max_cluster=format!("x{}", "\u{301}".repeat(MAX_CLUSTER-1));
        b.write(format!("\x1b[2J\x1b[H{max_cluster}|").as_bytes());
        snap(&mut b,&mut cells,&mut store,&mut m,&mut damage,&mut spans,false);
        assert_eq!(suffix(&store,0).len(),MAX_CLUSTER-3);
        assert!(full_text(&cells,&store).contains(&max_cluster));
        b.write(b"\x1b[2J\x1b[Hplain");
        snap(&mut b,&mut cells,&mut store,&mut m,&mut damage,&mut spans,false);
        assert!(store.as_ref().is_none_or(|s|s.is_empty()));
        // FFI lifecycle must release an empty sidecar to zero ordinary allocation.
        let mut handle=ptr::null_mut();
        unsafe{with_store(&mut handle,|slot|{
            slot.unwrap().get_or_insert_with(Default::default).set(0,&[0x308]);
        });}
        assert!(!handle.is_null());
        unsafe{with_store(&mut handle,|slot|slot.unwrap().as_mut().unwrap().clear());}
        assert!(handle.is_null());
    }
    #[derive(Default, Debug)]
    struct Observed {
        count: usize,
        row: i32,
        col: i32,
        pixels: Vec<u8>,
        format: u32,
    }
    unsafe extern "C" fn capture(p: *mut c_void, img: *const MytermImage) {
        let o = unsafe { &mut *p.cast::<Observed>() };
        let i = unsafe { &*img };
        o.count += 1;
        o.row = i.row;
        o.col = i.col;
        o.format = i.format;
        if i.len <= 16 && !i.pixels.is_null() {
            o.pixels
                .extend_from_slice(unsafe { std::slice::from_raw_parts(i.pixels, i.len) })
        }
    }
    fn images(b: &mut Backend) -> Observed {
        let mut o = Observed::default();
        b.visit_images(2, capture, (&mut o as *mut Observed).cast());
        o
    }
    #[test]
    fn invalid_crop_skips_only_that_placement_in_best_effort_visit() {
        let mut b = backend();
        b.write(b"\x1b_Ga=T,t=d,f=32,s=1,v=1,i=73,c=1,r=1,C=1,z=2,q=2;AAD//w==\x1b\\");
        b.write(b"\x1b_Ga=T,t=d,f=32,s=1,v=1,i=74,c=1,r=1,C=1,z=1,q=2;/wAA/w==\x1b\\");
        let revision = b.prepare_images().unwrap();
        assert_ne!(revision, 0);
        // Inject a bad crop after native preparation, bypassing parser clipping.
        b.render.as_mut().unwrap().placements[0].src_x = u32::MAX;
        let mut o = Observed::default();
        let out = (&mut o as *mut Observed).cast();
        assert_eq!(b.visit_images(2, capture, out), 1);
        assert_eq!(o.pixels, [0, 0, 255, 255]);
        assert!(!b.visit_images_at(2, revision, capture, out));
        assert_eq!(o.count, 1);
        assert!(!b.render.as_ref().unwrap().image_complete);
    }
    #[test]
    fn actual_kitty_layer_offsets_keep_callback_order_and_retire_with_vector() {
        let mut b = backend();
        // Kitty z ranges place images below background, below text, and above text.
        // Use distinct colors/positions so filtering/order cannot pass on counts alone.
        b.write(b"\x1b[3;2H\x1b_Ga=T,t=d,f=32,s=1,v=1,i=71,c=1,r=1,C=1,z=-2000000000,q=2;/wAA/w==\x1b\\");
        b.write(b"\x1b[4;2H\x1b_Ga=T,t=d,f=32,s=1,v=1,i=72,c=1,r=1,C=1,z=-1,q=2;AP8A/w==\x1b\\");
        b.write(b"\x1b[5;2H\x1b_Ga=T,t=d,f=32,s=1,v=1,i=73,c=1,r=1,C=1,z=2,q=2;AAD//w==\x1b\\");
        b.write(b"\x1b[6;2H\x1b_Ga=T,t=d,f=32,s=1,v=1,i=74,c=1,r=1,C=1,z=1,q=2;/wAA/w==\x1b\\");
        let revision = b.prepare_images().expect("native image preparation");
        assert_ne!(revision, 0);
        for _ in 0..3 {
            for (layer, expected) in [
                (0, &[255, 0, 0, 255][..]),
                (1, &[0, 255, 0, 255][..]),
                (2, &[255, 0, 0, 255, 0, 0, 255, 255][..]),
            ] {
                let r = b.render.as_ref().unwrap();
                let old = r.placements.iter().filter(|p| p.layer == layer)
                    .cloned().collect::<Vec<_>>();
                assert_eq!(&r.placements[r.placement_layers.range(layer as usize)], old.as_slice());
                let mut observed = Observed::default();
                assert!(b.visit_images_at(layer, revision, capture, (&mut observed as *mut Observed).cast()));
                assert_eq!(observed.count, expected.len() / 4);
                assert_eq!(observed.pixels, expected);
            }
        }
        let mut invalid = Observed::default();
        for layer in [3, u32::MAX] {
            assert!(!b.visit_images_at(layer, revision, capture, (&mut invalid as *mut Observed).cast()));
        }
        assert_eq!(invalid.count, 0);

        b.write(b"\x1b_Ga=d,d=I,i=72,q=2;\x1b\\");
        let changed = b.prepare_images().expect("deleted layer preparation");
        assert_ne!(changed, 0);
        assert_ne!(changed, revision);
        assert!(!b.visit_images_at(1, revision, capture, (&mut invalid as *mut Observed).cast()));
        let r = b.render.as_ref().unwrap();
        assert_eq!(r.placement_layers.range(1).len(), 0);
        let mut observed = Observed::default();
        assert!(b.visit_images_at(1, changed, capture, (&mut observed as *mut Observed).cast()));
        assert_eq!(observed.count, 0);

        b.write(b"\x1b_Ga=d,d=I,i=71,q=2;\x1b\\\x1b_Ga=d,d=I,i=73,q=2;\x1b\\\x1b_Ga=d,d=I,i=74,q=2;\x1b\\");
        let mut cells = vec![MytermCell::default(); 80 * 25];
        let mut meta = MytermSnapshot::default();
        unsafe { b.snapshot(cells.as_mut_ptr(), cells.len(), &mut meta) };
        assert_eq!(meta.has_images, 0);
        let r = b.render.as_ref().unwrap();
        assert!(r.placements.is_empty() && r.placements_next.is_empty());
        for layer in 0..3 { assert_eq!(r.placement_layers.range(layer), 0..0); }
    }
    fn repeated_image(count: usize) -> Backend {
        let mut b = backend();
        b.write(b"\x1b_Ga=t,f=32,s=1,v=1,i=42,q=2;/wAA/w==\x1b\\");
        for id in 1..=count {
            b.write(format!("\x1b_Ga=p,i=42,p={id},c=1,r=1,C=1,q=2;\x1b\\").as_bytes());
        }
        assert_ne!(b.prepare_images().unwrap(), 0);
        b
    }
    #[test]
    fn repeated_image_checks_each_crop_and_generation() {
        let mut b = repeated_image(4);
        let revision = b.image_revision;
        let placements = &mut b.render.as_mut().unwrap().placements;
        placements[1].src_x = u32::MAX;
        placements[2].generation ^= 1;
        let seen = images(&mut b);
        assert_eq!(seen.count, 2);
        assert_eq!(seen.pixels, [255,0,0,255].repeat(2));
        let mut exact = Observed::default();
        assert!(!b.visit_images_at(2, revision, capture, (&mut exact as *mut Observed).cast()));
        assert_eq!(exact.count, 1);
        b.write(b"\x1b_Ga=T,f=32,s=1,v=1,i=42,c=1,r=1,C=1,q=2;AP8A/w==\x1b\\");
        assert_eq!(images(&mut b).pixels, [0,255,0,255]);
    }

    #[test]
    #[ignore = "diagnostic release benchmark"]
    fn benchmark_repeated_image_visits() {
        unsafe extern "C" fn consume(_: *mut c_void, image: *const MytermImage) {
            std::hint::black_box(unsafe { *(*image).pixels });
        }
        for count in [1, 1024] {
            let mut b = repeated_image(count);
            let start = Instant::now();
            let rounds = 4_194_304 / count;
            for _ in 0..rounds {
                assert_eq!(b.visit_images(2, consume, ptr::null_mut()), count);
            }
            eprintln!("{count} placements: {} us for {} visits", start.elapsed().as_micros(), rounds);
        }
    }
    #[test]
    fn deleting_placements_keeps_pixels_but_releases_large_viewport_buffers() {
        let mut b = repeated_image(1024);
        assert_eq!(b.render.as_ref().unwrap().placements.len(), 1024);
        b.write(b"text");
        b.prepare_images().unwrap();
        b.write(b"\x1b[25;1H\n");
        b.prepare_images().unwrap();
        let r = b.render.as_ref().unwrap();
        assert!(r.placements.is_empty());
        assert!(r.placements.capacity() >= 1024 && r.placements_next.capacity() >= 1024);
        b.scroll(Some(1));
        let old = b.prepare_images().unwrap();
        assert_eq!(b.render.as_ref().unwrap().placements.len(), 1024);
        b.write(b"\x1b_Ga=d,d=i,i=42,q=2;\x1b\\");
        assert_ne!(b.prepare_images().unwrap(), 0);
        assert_eq!(b.image_bytes, 4);
        let r = b.render.as_ref().unwrap();
        assert!(r.placements.is_empty());
        let retained = (r.placements.capacity()+r.placements_next.capacity()) * size_of::<Placement>();
        assert_eq!(retained,0,"retained obsolete placement bytes");
        assert_eq!(b.image_damage(old,b.image_revision).kind,1);
        b.scroll(None);
        b.write(b"\x1b[H\x1b_Ga=p,i=42,p=12,c=1,r=1,C=1,q=2;\x1b\\");
        assert_eq!(images(&mut b).pixels, [255,0,0,255]);
    }
    #[test]
    fn retained_kitty_pixels_do_not_block_text_paints_after_scrolling() {
        let mut b = backend();
        let mut cells = vec![MytermCell::default(); 80 * 25];
        let mut meta = MytermSnapshot::default();
        let mut revision = 0;
        let mut damage = [0u64; 4];
        let mut spans = [MytermDamageSpan::default(); 256];
        let mut snap = |b: &mut Backend| {
            let previous = revision;
            unsafe {
                b.snapshot_detail_images(cells.as_mut_ptr(), cells.len(), &mut meta,
                    damage.as_mut_ptr(), spans.as_mut_ptr(), previous == 0, previous, &mut revision);
            }
            (meta.has_images, revision)
        };
        b.write(b"\x1b[3;2H\x1b_Ga=T,t=d,f=32,s=1,v=1,i=42,c=1,r=1,C=1,q=2;/wAA/w==\x1b\\");
        assert_eq!(snap(&mut b).0, 1);
        b.write(&b"next\r\n".repeat(40));
        assert_eq!(b.image_bytes, 4);
        let (visible, text) = snap(&mut b);
        assert!(b.render.as_ref().unwrap().placements.is_empty());
        assert_ne!(text, 0);
        assert_eq!(visible, 0, "offscreen Kitty image triggered paint locks");
        b.write(b"cursor");
        assert_eq!(snap(&mut b), (0, text));
        b.write(b"\x1b[?2026hheld");
        assert_eq!(snap(&mut b), (0, 0), "held text frame requested image layers");
        b.release_hold();
        assert_eq!(snap(&mut b), (0, text));
        b.scroll(Some(18));
        assert_eq!(snap(&mut b).0, 1);
        assert_eq!(images(&mut b).pixels, [255,0,0,255]);
        b.scroll(None);
        assert_eq!(snap(&mut b).0, 0);
    }
    #[test]
    fn inactive_kitty_storage_does_not_request_visible_layers() {
        let mut b = backend();
        let mut cells = vec![MytermCell::default(); 80 * 25];
        let mut meta = MytermSnapshot::default();
        let mut revision = 0;
        let mut damage = [0u64; 4];
        let mut spans = [MytermDamageSpan::default(); 256];
        let mut snap = |b: &mut Backend| {
            let previous = revision;
            unsafe {
                b.snapshot_detail_images(cells.as_mut_ptr(), cells.len(), &mut meta,
                    damage.as_mut_ptr(), spans.as_mut_ptr(), previous == 0, previous, &mut revision);
            }
            (meta.has_images, revision)
        };
        b.write(b"\x1b_Ga=T,t=d,f=32,s=1,v=1,i=42,c=1,r=1,q=2;/wAA/w==\x1b\\");
        let (visible, primary) = snap(&mut b);
        assert_eq!(visible, 1);
        assert_ne!(primary,0);
        b.write(b"\x1b[?1049honly text");
        let (visible, alternate) = snap(&mut b);
        assert_eq!(b.image_bytes, 4);
        assert_ne!(primary, alternate);
        assert_eq!(visible, 0, "primary image must not trigger alternate-screen paint locks");
        b.write(b"more text");
        assert_eq!(snap(&mut b), (0, alternate));
        b.write(b"\x1b[?1049l");
        let (visible, restored) = snap(&mut b);
        assert_eq!(visible, 1);
        assert_ne!(restored, alternate);
        let mut o = Observed::default();
        assert!(b.visit_images_at(2, restored, capture, (&mut o as *mut Observed).cast()));
        assert_eq!(o.pixels, [255, 0, 0, 255]);
    }
    #[test]
    fn versioned_images_preserve_static_damage_and_reject_stale_paints(){
        let mut b=backend();
        let mut cells=vec![MytermCell::default();80*25];
        let mut meta=MytermSnapshot::default();
        let mut damage=[0u64;4];
        let mut spans=[MytermDamageSpan::default();256];
        let snap=|b:&mut Backend,cells:&mut Vec<MytermCell>,meta:&mut MytermSnapshot,damage:&mut [u64;4],spans:&mut [MytermDamageSpan;256],previous:u64,force:bool|{
            let mut revision=0;
            unsafe{b.snapshot_detail_images(cells.as_mut_ptr(),cells.len(),meta,damage.as_mut_ptr(),spans.as_mut_ptr(),force,previous,&mut revision)};
            revision
        };
        b.write(b"\x1b[3;2H\x1b_Ga=T,t=d,f=32,s=1,v=1,i=42,c=1,r=1,C=1,q=2;/wAA/w==\x1b\\");
        let a=snap(&mut b,&mut cells,&mut meta,&mut damage,&mut spans,0,true);
        assert_ne!(a,0);
        let mut o=Observed::default();
        assert!(b.visit_images_at(2,a,capture,(&mut o as *mut Observed).cast()));
        assert_eq!(o.pixels,[255,0,0,255]);
        b.write(b"\x1b[9;10Hhello");
        let same=snap(&mut b,&mut cells,&mut meta,&mut damage,&mut spans,a,false);
        assert_eq!(same,a,"text-only mutation must not change graphics revision");
        assert_eq!(spans[8],MytermDamageSpan{first:9,last:14});
        assert!(spans.iter().enumerate().all(|(y,s)|y==8||s.first==s.last));
        let mut full=vec![MytermCell::default();80*25];
        unsafe{b.snapshot(full.as_mut_ptr(),full.len(),&mut meta)};
        assert_eq!(cells,full);
        // Same ID and dimensions, different image bytes: reject before callbacks.
        b.write(b"\x1b[3;2H\x1b_Ga=T,t=d,f=32,s=1,v=1,i=42,c=1,r=1,C=1,q=2;AP8A/w==\x1b\\");
        let mut stale=Observed::default();
        for layer in 0..3{assert!(!b.visit_images_at(layer,a,capture,(&mut stale as *mut Observed).cast()));}
        assert_eq!(stale.count,0);
        let changed=snap(&mut b,&mut cells,&mut meta,&mut damage,&mut spans,a,false);
        assert_ne!(changed,0);assert_ne!(changed,a);
        let d=b.image_damage(a,changed);assert_eq!(d.kind,1);
        assert!(d.x0<d.x1&&d.y0<d.y1);
        assert_eq!(b.image_damage(0,changed).kind,2);

        let mut current=Observed::default();
        assert!(b.visit_images_at(2,changed,capture,(&mut current as *mut Observed).cast()));
        assert_eq!(current.pixels,[0,255,0,255]);
        b.write(b"\x1b[25;1H\n");
        assert!(!b.visit_images_at(2,changed,capture,(&mut stale as *mut Observed).cast()));
        let moved=snap(&mut b,&mut cells,&mut meta,&mut damage,&mut spans,changed,false);
        assert_ne!(moved,0);assert_ne!(moved,changed);
        let moved_damage=b.image_damage(changed,moved);assert_eq!(moved_damage.kind,1);
        assert!(moved_damage.y0<=d.y0&&moved_damage.y1>=d.y1);
        assert_eq!(b.image_damage(a,moved).kind,2,"skipped snapshot must repaint full");

        b.release_render();
        let reopened=snap(&mut b,&mut cells,&mut meta,&mut damage,&mut spans,moved,false);
        assert_ne!(reopened,0);assert_ne!(reopened,moved);
        b.write(b"\x1b[?1049h");
        assert!(!b.visit_images_at(2,reopened,capture,(&mut stale as *mut Observed).cast()));
        b.write(b"\x1b[?1049l\x1b_Ga=d,d=I,i=42,q=2;\x1b\\");
        assert!(!b.visit_images_at(2,reopened,capture,(&mut stale as *mut Observed).cast()));
    }

    #[test]
    fn actual_kitty_query_render_scroll_alt_and_delete() {
        let mut b = backend();
        b.write(b"\x1b_Ga=q,t=d,f=24,s=1,v=1,i=7;AAAA\x1b\\");
        let reply: Vec<_> = mutex(&b.shared.commands).input.drain(..).collect();
        assert!(
            String::from_utf8_lossy(&reply).contains("i=7;OK"),
            "query {reply:?}"
        );
        b.write(b"\x1b[3;2H\x1b_Ga=T,t=d,f=32,s=1,v=1,i=42,c=1,r=1,C=1,q=2;/wAA/w==\x1b\\");
        let o = images(&mut b);
        assert_eq!(o.count, 1, "{o:?}");
        assert_eq!((o.row, o.col), (2, 1));
        assert_eq!(o.format, 1);
        assert_eq!(o.pixels, [255, 0, 0, 255]);
        b.write(b"\x1b[25;1H\n");
        assert_eq!(images(&mut b).row, 1);
        b.write(b"\x1b[?1049h");
        assert_eq!(images(&mut b).count, 0);
        b.write(b"\x1b[?1049l");
        assert_eq!(images(&mut b).count, 1);
        b.write(b"\x1b_Ga=d,d=I,i=42,q=2;\x1b\\");
        assert_eq!(images(&mut b).count, 0);
        assert_eq!(b.memory().unwrap().image_bytes, 0);
    }
    #[test]
    fn image_charge_does_not_scan_history_and_matches_both_screens() {
        let size=Size::new(120,25).unwrap();
        let shared=Arc::new(Shared::new(size).unwrap());
        let mut b=Backend::new(size,10_000,shared).unwrap();
        for _ in 0..11_000 {b.write(b"a colored history line \x1b[31mred\x1b[0m\r\n");}
        let initial=b.full_memory_queries.get();
        for _ in 0..200 {
            b.write(b"\x1b]0;title\x1b\\\x1b]7;file:///tmp\x1b\\\x1b]9;notice\x1b\\");
        }
        assert_eq!(b.full_memory_queries.get(),initial,"PTY command accounting scanned full page list");
        let compare=|b:&Backend|{assert_eq!(b.kitty_image_bytes(),b.memory().map(|m|m.image_bytes));assert_eq!(Some(b.image_bytes),b.kitty_image_bytes());};
        compare(&b);
        b.write(b"\x1b_Ga=T,t=d,f=32,s=1,v=1,i=42,c=1,r=1,q=2;/wAA/w==\x1b\\");
        compare(&b);assert_eq!(b.image_bytes,4);
        b.write(b"\x1b[?1049h\x1b_Ga=T,t=d,f=32,s=1,v=1,i=53,c=1,r=1,q=2;AAD//w==\x1b\\");
        compare(&b);assert_eq!(b.image_bytes,8);
        b.write(b"\x1b_Ga=d,d=I,i=53,q=2;\x1b\\");compare(&b);
        b.write(b"\x1b[?1049l\x1b_Ga=d,d=I,i=42,q=2;\x1b\\");compare(&b);assert_eq!(b.image_bytes,0);
    }

    // Diagnostic only: compare the previous general memory walk with the
    // image-only ABI on the identical terminal and retained pages. Alternate
    // order to reduce thermal/cache bias; no flaky timing threshold in CI.
    #[test]
    #[ignore = "matched release-build accounting microbenchmark"]
    fn bench_image_accounting_query_cost() {
        use std::hint::black_box;
        const QUERIES: usize = 20_000;
        for lines in [0, 1_000, 10_000] {
            let size = Size::new(120, 25).unwrap();
            let shared = Arc::new(Shared::new(size).unwrap());
            let mut b = Backend::new(size, 10_000, shared).unwrap();
            for _ in 0..lines {
                b.write(b"deterministic colored history \x1b[31mxyz\x1b[0m\r\n");
            }
            b.write(b"\x1b_Ga=T,t=d,f=32,s=1,v=1,i=42,c=1,r=1,q=2;/wAA/w==\x1b\\");
            let expected = b.memory().unwrap().image_bytes;
            assert_eq!(expected, 4);
            let sb = term_get::<GhosttyTerminalScrollbar>(b.term, GHOSTTY_TERMINAL_DATA_SCROLLBAR).unwrap();
            let retained = sb.total.saturating_sub(sb.len);
            assert_eq!(b.kitty_image_bytes(), Some(expected));
            for pass in 0..4 {
                for full in if pass % 2 == 0 { [true, false] } else { [false, true] } {
                    let start = Instant::now();
                    let mut sum = 0u64;
                    for _ in 0..QUERIES {
                        let charge = if full { b.memory().unwrap().image_bytes } else { b.kitty_image_bytes().unwrap() };
                        sum = sum.wrapping_add(black_box(charge));
                    }
                    let ns = start.elapsed().as_nanos() as f64 / QUERIES as f64;
                    assert_eq!(sum, expected * QUERIES as u64);
                    eprintln!("image_accounting lines={lines} retained={retained} pass={pass} full={full} ns_per_query={ns:.2}");
                }
            }
        }
    }

    #[test]
    fn animation_never_exposed_stays_parked_then_resumes() {
        let mut b=backend();
        b.write(b"\x1b_Ga=T,f=32,i=1,s=1,v=1,c=1,r=1;/wAA/w==\x1b\\\x1b_Ga=f,f=32,i=1,s=1,v=1,z=40;AAD//w==\x1b\\\x1b_Ga=a,i=1,r=1,z=30\x1b\\\x1b_Ga=a,i=1,s=3\x1b\\");
        assert!(!b.visible && b.animation_due.is_none() && b.render.is_none());
        assert!(b.deadline().is_none(),"never-exposed animation scheduled a worker wake");
        let initial=b.storage_generation();
        unsafe {b.snapshot(ptr::null_mut(),0,ptr::null_mut());}
        b.run_timeouts();
        assert_eq!(b.storage_generation(),initial);assert!(b.animation_due.is_none());
        let mut cells=vec![MytermCell::default();80*25];
        unsafe{b.snapshot(cells.as_mut_ptr(),cells.len(),ptr::null_mut());}
        assert!(b.visible&&b.animation_due.is_some()&&b.render.is_some());
        let first=images(&mut b);assert_eq!(first.pixels,[255,0,0,255]);
        b.started=Instant::now()-Duration::from_millis(100);
        b.animation_due=Some(Instant::now());b.run_timeouts();
        assert_eq!(images(&mut b).pixels,[0,0,255,255]);
        b.release_render();let frozen=b.storage_generation();b.run_timeouts();
        assert!(!b.visible&&b.animation_due.is_none());assert_eq!(b.storage_generation(),frozen);
        unsafe{b.snapshot(cells.as_mut_ptr(),cells.len(),ptr::null_mut());}
        assert!(b.visible&&b.animation_due.is_some());
    }

    #[test]
    fn kitty_zlib_output_adheres_to_configured_storage_before_inflate() {
        let mut b=backend();
        set(b.term,GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT,&128u64).unwrap();
        // Near-cap exact valid 8x4 RGBA image, split into two real chunk packets.
        b.write(b"\x1b_Ga=T,t=d,f=32,o=z,s=8,v=4,c=2,r=2,i=10,m=1,q=2;eJwTVDL+Lw==\x1b\\");
        b.write(b"\x1b_Gm=0;OIAYABHFLKE=\x1b\\");
        assert_eq!(b.memory().unwrap().image_bytes,128);
        unsafe extern "C" fn exact(opaque:*mut c_void,img:*const MytermImage){
            let Some(img)=(unsafe{img.as_ref()})else{return;};
            if img.len==128&&!img.pixels.is_null(){
                let pixels=unsafe{std::slice::from_raw_parts(img.pixels,img.len)};
                *unsafe{&mut *opaque.cast::<bool>()}=pixels.chunks_exact(4).all(|p|p==[17,34,51,255]);
            }
        }
        let mut valid=false;b.visit_images(2,exact,(&mut valid as *mut bool).cast());assert!(valid);
        b.write(b"\x1b_Ga=d,d=I,i=10,q=2;\x1b\\");
        assert_eq!(b.memory().unwrap().image_bytes,0);
        // Declared 4096-byte image rejected against 128-byte storage cap.
        b.write(b"\x1b_Ga=T,t=d,f=32,o=z,s=32,v=32,i=11,q=2;eJwTVDL+LziAGAARxSyh\x1b\\");
        assert_eq!(b.memory().unwrap().image_bytes,0);
        // 1x1 declared but actual inflate 64 bytes: exact normal-image
        // output limit catches it before growing, even below storage cap.
        b.write(b"\x1b_Ga=T,t=d,f=32,o=z,s=1,v=1,i=12,q=2;eJxjYKAMAAAAQAAB\x1b\\");
        assert_eq!(b.memory().unwrap().image_bytes,0);
        b.write(b"\x1b_Ga=T,t=d,f=32,o=z,s=8,v=4,i=13,q=2;eJwTVDL+LziAGAARxQ==\x1b\\");
        assert_eq!(b.memory().unwrap().image_bytes,0);
        // Subsequent ordinary valid transfer still succeeds.
        b.write(b"\x1b_Ga=T,t=d,f=32,s=1,v=1,i=14,q=2;AAD//w==\x1b\\");
        assert_eq!(b.memory().unwrap().image_bytes,4);
    }
    #[test]
    fn compression_deadline_wakes_only_on_transition() {
        let mut b = backend();
        let pending = |b: &Backend| {
            let mut fd = libc::pollfd {
                fd: b.shared.command.fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut fd, 1, 0) };
            assert!(ready >= 0);
            fd.revents & libc::POLLIN != 0
        };
        b.shared.command.drain();
        for _ in 0..100 {
            b.write(b"scrollback row\r\n");
            if b.compression_due.is_some() {
                break;
            }
        }
        let deadline = b.compression_due.expect("history schedules compression");
        assert!(pending(&b), "first deadline must wake the worker");
        b.shared.command.drain();
        let activity = b.activity;
        for _ in 0..100 {
            b.write(b"scrollback row\r\n");
            assert_eq!(b.compression_due, Some(deadline));
            assert!(!pending(&b), "unchanged deadline must not wake worker");
        }
        assert_ne!(b.activity, activity, "exercise actual history mutation");
        b.write(b"\x1b[3J");
        assert!(b.compression_due.is_none(), "empty history cancels deadline");
        assert!(pending(&b), "cancellation must update worker timeout");
        b.shared.command.drain();
        b.write(b"x");
        assert!(!pending(&b), "without history no new deadline");
    }
    #[test]
    fn memory_and_hidden_render_cache() {
        let mut b = backend();
        let mut cells = vec![MytermCell::default(); 80 * 25];
        unsafe { b.snapshot(cells.as_mut_ptr(), cells.len(), ptr::null_mut()) };
        assert!(b.render.is_some());
        b.release_render();
        assert!(b.render.is_none());
        for _ in 0..3000 {
            b.write(b"a repeated sparse line\r\n");
        }
        let before = b.memory().unwrap();
        for _ in 0..64 {
            if b.compression_due.is_none() {
                break;
            }
            b.compression_due = Some(Instant::now());
            b.run_timeouts();
        }
        let after = b.memory().unwrap();
        eprintln!(
            "before resident={} after={} compressed_pages={} virtual={} supported={}",
            before.resident_bytes,
            after.resident_bytes,
            after.compressed_pages,
            after.virtual_bytes,
            after.compression_supported
        );
        assert!(b.render.is_none());
        assert_eq!(after.image_bytes, 0);
        assert!(after.virtual_bytes > 0);
        if after.compressed_pages > 0 {
            assert!(after.resident_bytes < before.resident_bytes);
        }
    }
    fn base64(bytes: &[u8]) -> String {
        const MAP: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for ch in bytes.chunks(3) {
            let v = (ch[0] as u32) << 16
                | (ch.get(1).copied().unwrap_or(0) as u32) << 8
                | ch.get(2).copied().unwrap_or(0) as u32;
            out.push(MAP[((v >> 18) & 63) as usize] as char);
            out.push(MAP[((v >> 12) & 63) as usize] as char);
            out.push(if ch.len() > 1 {
                MAP[((v >> 6) & 63) as usize] as char
            } else {
                '='
            });
            out.push(if ch.len() > 2 {
                MAP[(v & 63) as usize] as char
            } else {
                '='
            });
        }
        out
    }
    #[test]
    fn contended_render_release_is_nonblocking_and_stale_epochs_keep_new_snapshot() {
        let size=Size::new(8,4).unwrap();
        let shared=Arc::new(Shared::new(size).unwrap());
        let terminal=std::sync::Mutex::new(Backend::new(size,100,shared.clone()).unwrap());
        let mut cells=vec![MytermCell::default();32];
        let mut held=mutex(&terminal);
        held.write(b"fixture");
        unsafe{held.snapshot(cells.as_mut_ptr(),cells.len(),ptr::null_mut());}
        assert!(held.render.is_some()&&held.visible);
        let stale=shared.request_render_release();
        // Same-thread lock makes an accidental blocking implementation
        // deadlock deterministically rather than rely on timing.
        assert!(!super::super::try_render_release(&shared,&terminal,stale));
        assert_eq!(shared.pending_render_release(),stale);
        drop(held);
        shared.set_render_interest(true);
        let mut held=mutex(&terminal);
        unsafe{held.snapshot(cells.as_mut_ptr(),cells.len(),ptr::null_mut());}
        assert!(held.render.is_some()&&held.visible);
        drop(held);
        assert!(super::super::try_render_release(&shared,&terminal,stale));
        assert!(mutex(&terminal).render.is_some());
        // A fresh hidden request remains pending despite retrying the old
        // token; the real worker admission consumes the exact current token.
        let latest=shared.request_render_release();
        assert_ne!(latest,stale);
        assert!(super::super::try_render_release(&shared,&terminal,stale));
        assert_eq!(shared.pending_render_release(),latest);
        assert!(super::super::try_render_release(&shared,&terminal,latest));
        let mut held=mutex(&terminal);
        assert!(held.render.is_none()&&!held.visible);
        let preview=shared.request_render_release();
        unsafe{held.snapshot(cells.as_mut_ptr(),cells.len(),ptr::null_mut());}
        drop(held);
        assert!(super::super::try_render_release(&shared,&terminal,preview));
        assert!(mutex(&terminal).render.is_some());
    }

    #[test]
    fn png_rgba_is_actually_decoded() {
        let mut bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut bytes, 1, 1);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&[1, 2, 3, 255]).unwrap();
        }
        let mut b = backend();
        let cmd = format!(
            "\x1b_Ga=T,f=100,i=43,c=1,r=1,C=1,q=2;{}\x1b\\",
            base64(&bytes)
        );
        b.write(cmd.as_bytes());
        let o = images(&mut b);
        assert_eq!(o.count, 1, "{o:?}");
        assert_eq!(o.pixels, [1, 2, 3, 255]);
    }
}

/// One lazy encoder and reusable event per active mouse-reporting session.
struct MouseEncoder {
    encoder: GhosttyMouseEncoder,
    event: GhosttyMouseEvent,
}
impl MouseEncoder {
    fn new() -> io::Result<Self> {
        let mut mouse = Self {
            encoder: ptr::null_mut(),
            event: ptr::null_mut(),
        };
        unsafe {
            checked(ghostty_mouse_encoder_new(ptr::null(), &mut mouse.encoder))?;
            checked(ghostty_mouse_event_new(ptr::null(), &mut mouse.event))?;
            checked(ghostty_mouse_encoder_set(
                mouse.encoder,
                GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL,
                (&true as *const bool).cast(),
            ))?;
        }
        Ok(mouse)
    }
    fn encode(
        &mut self,
        terminal: GhosttyTerminal,
        contract: Option<(GhosttyMouseTrackingMode,GhosttyMouseFormat)>,
        action: u32,
        button: u32,
        mods: u16,
        pressed: bool,
        x: f32,
        y: f32,
        geometry: &GhosttyMouseEncoderSize,
        send: impl FnOnce(&[u8]) -> bool,
    ) -> i32 {
        let result = (|| unsafe {
            if let Some((tracking,format))=contract{
                checked(ghostty_mouse_encoder_set(self.encoder,GHOSTTY_MOUSE_ENCODER_OPT_EVENT,(&tracking as *const GhosttyMouseTrackingMode).cast()))?;
                checked(ghostty_mouse_encoder_set(self.encoder,GHOSTTY_MOUSE_ENCODER_OPT_FORMAT,(&format as *const GhosttyMouseFormat).cast()))?;
            }else{checked(ghostty_mouse_encoder_set_from_terminal(self.encoder,terminal))?;}
            checked(ghostty_mouse_encoder_set(
                self.encoder,
                GHOSTTY_MOUSE_ENCODER_OPT_SIZE,
                (geometry as *const GhosttyMouseEncoderSize).cast(),
            ))?;
            checked(ghostty_mouse_encoder_set(
                self.encoder,
                GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED,
                (&pressed as *const bool).cast(),
            ))?;
            checked(ghostty_mouse_event_set_action(self.event, action))?;
            if button == 0 {
                checked(ghostty_mouse_event_clear_button(self.event))?;
            } else {
                checked(ghostty_mouse_event_set_button(self.event, button))?;
            }
            checked(ghostty_mouse_event_set_mods(self.event, mods))?;
            checked(ghostty_mouse_event_set_position(
                self.event,
                GhosttyMousePosition { x, y },
            ))?;
            let mut buf = [0u8; 128];
            let mut n = 0;
            checked(ghostty_mouse_encoder_encode(
                self.encoder,
                self.event,
                buf.as_mut_ptr(),
                buf.len(),
                &mut n,
            ))?;
            if n > buf.len() {
                return Err(io::Error::other("mouse encoder length"));
            }
            Ok(if n == 0 {
                0
            } else if send(&buf[..n]) {
                1
            } else {
                -1
            })
        })();
        result.unwrap_or(-1)
    }
}
impl Drop for MouseEncoder {
    fn drop(&mut self) {
        unsafe {
            if !self.event.is_null() {
                ghostty_mouse_event_free(self.event);
            }
            if !self.encoder.is_null() {
                ghostty_mouse_encoder_free(self.encoder);
            }
        }
    }
}
impl Backend {
    pub fn mouse_input(
        &mut self,
        action: u32,
        button: u32,
        mods: u16,
        pressed: bool,
        x: f32,
        y: f32,
        cell_width: u32,
        cell_height: u32,
    ) -> i32 {
        let shared = self.shared.clone();
        self.prepare_mouse(action, button, mods, pressed, x, y, cell_width, cell_height,
            |bytes| shared.enqueue(bytes, if action == GHOSTTY_MOUSE_ACTION_RELEASE { RESPONSE_LIMIT } else { 0 }))
    }
    pub(super) fn pointer_encode_contract(&mut self,mode:u32,cols:u32,rows:u32,w:u32,h:u32,
        action:u32,button:u32,mods:u16,pressed:bool,x:f32,y:f32,send:impl FnOnce(&[u8])->bool)->i32{
        #[cfg(test)]
        if self.pointer_failures!=0{self.pointer_failures-=1;return -1;}
        if action>2||button>11||!x.is_finite()||!y.is_finite()||cols==0||cols>512||rows==0||rows>256||w==0||w>4096||h==0||h>4096{return -1;}
        let tracking=if mode&(1<<6)!=0{GHOSTTY_MOUSE_TRACKING_ANY}
            else if mode&(1<<5)!=0{GHOSTTY_MOUSE_TRACKING_BUTTON}
            else if mode&(1<<9)!=0{GHOSTTY_MOUSE_TRACKING_X10}
            else if mode&(1<<4)!=0{GHOSTTY_MOUSE_TRACKING_NORMAL}
            else{GHOSTTY_MOUSE_TRACKING_NONE};
        let format=if mode&(1<<12)!=0{GHOSTTY_MOUSE_FORMAT_SGR_PIXELS}
            else if mode&(1<<7)!=0{GHOSTTY_MOUSE_FORMAT_SGR}
            else if mode&(1<<11)!=0{GHOSTTY_MOUSE_FORMAT_URXVT}
            else if mode&(1<<10)!=0{GHOSTTY_MOUSE_FORMAT_UTF8}
            else{GHOSTTY_MOUSE_FORMAT_X10};
        if tracking==GHOSTTY_MOUSE_TRACKING_NONE{self.reset_mouse_encoder();return 0;}
        if self.mouse.is_none(){let Ok(mouse)=MouseEncoder::new()else{return -1;};self.mouse=Some(mouse);}
        let g=GhosttyMouseEncoderSize{size:size_of::<GhosttyMouseEncoderSize>(),screen_width:cols*w,screen_height:rows*h,cell_width:w,cell_height:h,..Default::default()};
        self.mouse.as_mut().unwrap().encode(self.term,Some((tracking,format)),action,button,mods,pressed,x,y,&g,send)
    }
    #[cfg(test)]
    pub(super) fn fail_next_pointer_encoding(&mut self){self.pointer_failures+=1;}
    pub(super) fn reset_mouse_encoder(&mut self) {
        if let Some(mouse)=&mut self.mouse { unsafe{ghostty_mouse_encoder_reset(mouse.encoder);} }
    }
    /// Encode once against the present terminal/encoder mode. The callback
    /// captures the exact bytes for FIFO admission; retry must never encode
    /// again (the encoder's last-cell cache is stateful).
    pub(super) fn prepare_mouse(
        &mut self,
        action: u32,
        button: u32,
        mods: u16,
        pressed: bool,
        x: f32,
        y: f32,
        cell_width: u32,
        cell_height: u32,
        send: impl FnOnce(&[u8]) -> bool,
    ) -> i32 {
        if action > 2
            || button > 11
            || !x.is_finite()
            || !y.is_finite()
            || cell_width == 0
            || cell_height == 0
            || cell_width > 4096
            || cell_height > 4096
        {
            return -1;
        }
        if !term_get::<bool>(self.term, GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING).unwrap_or(false) {
            // Forget a prior same-cell report when tracking is disabled.
            if let Some(mouse) = &mut self.mouse {
                unsafe {
                    ghostty_mouse_encoder_reset(mouse.encoder);
                }
            }
            return 0;
        }
        if self.mouse.is_none() {
            let Ok(mouse) = MouseEncoder::new() else {
                return -1;
            };
            self.mouse = Some(mouse);
        }
        let geometry = GhosttyMouseEncoderSize {
            size: size_of::<GhosttyMouseEncoderSize>(),
            screen_width: self.size.cols * cell_width,
            screen_height: self.size.rows * cell_height,
            cell_width,
            cell_height,
            ..Default::default()
        };
        self.mouse.as_mut().unwrap().encode(
            self.term,None,
            action,
            button,
            mods,
            pressed,
            x,
            y,
            &geometry,
            send,
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyAdmission {
    Untracked,
    NewOwner,
    ReleaseOwner,
}

struct Keyboard {
    encoder: GhosttyKeyEncoder,
    event: GhosttyKeyEvent,
}
impl Keyboard {
    fn new() -> io::Result<Self> {
        let mut k = Self {
            encoder: ptr::null_mut(),
            event: ptr::null_mut(),
        };
        unsafe {
            checked(ghostty_key_encoder_new(ptr::null(), &mut k.encoder))?;
            checked(ghostty_key_event_new(ptr::null(), &mut k.event))?;
        }
        Ok(k)
    }
    fn encode(
        &mut self,
        terminal: GhosttyTerminal,
        action: u32,
        key: u32,
        mods: u16,
        consumed: u16,
        unshifted: u32,
        text: &[u8],
        send: impl FnOnce(&[u8]) -> bool,
    ) -> i32 {
        let result = (|| unsafe {
            checked(ghostty_key_encoder_set_from_terminal(
                self.encoder,
                terminal,
            ))?;
            checked(ghostty_key_event_set_action(
                self.event,
                action as GhosttyKeyAction,
            ))?;
            checked(ghostty_key_event_set_key(self.event, key as GhosttyKey))?;
            checked(ghostty_key_event_set_mods(self.event, mods))?;
            checked(ghostty_key_event_set_consumed_mods(
                self.event,
                consumed & mods,
            ))?;
            checked(ghostty_key_event_set_composing(self.event, false))?;
            checked(ghostty_key_event_set_unshifted_codepoint(
                self.event, unshifted,
            ))?;
            checked(ghostty_key_event_set_utf8(
                self.event,
                GhosttyString {
                    ptr: if text.is_empty() {
                        ptr::null()
                    } else {
                        text.as_ptr()
                    },
                    len: text.len(),
                },
            ))?;
            let mut n = 0;
            let mut buf = [0u8; 128];
            let rc = ghostty_key_encoder_encode(
                self.encoder,
                self.event,
                buf.as_mut_ptr(),
                buf.len(),
                &mut n,
            );
            if rc == GHOSTTY_OUT_OF_SPACE && n > buf.len() && n <= 8192 {
                let mut large = vec![0; n];
                checked(ghostty_key_encoder_encode(
                    self.encoder,
                    self.event,
                    large.as_mut_ptr(),
                    large.len(),
                    &mut n,
                ))?;
                if n > large.len() {
                    return Err(io::Error::other("key encoder length"));
                }
                Ok(send(&large[..n]) as i32)
            } else {
                checked(rc)?;
                if n > buf.len() {
                    return Err(io::Error::other("key encoder length"));
                }
                Ok(send(&buf[..n]) as i32)
            }
        })();
        unsafe {
            let _ = ghostty_key_event_set_utf8(
                self.event,
                GhosttyString {
                    ptr: ptr::null(),
                    len: 0,
                },
            );
        }
        result.unwrap_or(-1)
    }
}
impl Drop for Keyboard {
    fn drop(&mut self) {
        unsafe {
            if !self.event.is_null() {
                ghostty_key_event_free(self.event);
            }
            if !self.encoder.is_null() {
                ghostty_key_encoder_free(self.encoder);
            }
        }
    }
}
impl Backend {
    fn follow_key_viewport(&mut self,active:Option<bool>){
        // Offset zero can also describe a .top anchor overlapping the
        // active grid. Only the native follow-mode boolean proves that
        // scrolling to bottom cannot change viewport ownership.
        if active==Some(true) {
            // No viewport or cursor mutation occurred in key encoding.
            // Preserve independent accounting/deadline work, but publish
            // only if it actually changed the native render generation.
            let generation=self.generation;
            self.observe_activity();
            self.account_images(false);
            if self.generation!=generation {self.shared.ready.signal();}
            // The accepted nonempty enqueue already signalled commands.
        } else {
            self.scroll(None);
            self.shared.ready.signal();
            self.shared.command.signal();
        }
    }
    pub fn key_input(
        &mut self,
        action: u32,
        key: u32,
        mods: u16,
        consumed: u16,
        unshifted: u32,
        text: &[u8],
    ) -> i32 {
        self.key_input_admitted(action,key,mods,consumed,unshifted,text,KeyAdmission::Untracked)
    }
    pub(super) fn key_input_admitted(
        &mut self,
        action: u32,
        key: u32,
        mods: u16,
        consumed: u16,
        unshifted: u32,
        text: &[u8],
        admission: KeyAdmission,
    ) -> i32 {
        self.key_input_admitted_view(action,key,mods,consumed,unshifted,text,admission,true)
    }
    pub(super) fn key_input_admitted_view(
        &mut self,action:u32,key:u32,mods:u16,consumed:u16,unshifted:u32,text:&[u8],
        admission:KeyAdmission,follow_view:bool,
    )->i32 {
        if action > 2
            || (admission == KeyAdmission::ReleaseOwner && (action != GHOSTTY_KEY_ACTION_RELEASE || !text.is_empty()))
            || (admission == KeyAdmission::NewOwner && action == GHOSTTY_KEY_ACTION_RELEASE)
            || key > GHOSTTY_KEY_PASTE as u32
            || text.len() > 1024
            || std::str::from_utf8(text).is_err()
            || text.iter().any(|b| *b < 0x20 || *b == 0x7f)
            || unshifted != 0 && char::from_u32(unshifted).is_none()
        {
            return -1;
        }
        if self.keyboard.is_none() {
            let Ok(k) = Keyboard::new() else {
                return -1;
            };
            self.keyboard = Some(k);
        }
        let kitty =
            term_get::<u8>(self.term, GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS).unwrap_or(0);
        let shared = &self.shared;
        let mut had_bytes = false;
        let rc = self.keyboard.as_mut().unwrap().encode(
            self.term,
            action,
            key,
            mods,
            consumed,
            unshifted,
            text,
            |bytes| {
                had_bytes = !bytes.is_empty();
                if admission == KeyAdmission::ReleaseOwner {
                    shared.enqueue_held_key_release(bytes)
                } else if bytes.is_empty() {
                    true
                } else if admission == KeyAdmission::NewOwner && kitty & 2 != 0 {
                    shared.enqueue_reported_key(bytes)
                } else {
                    shared.enqueue(bytes, if action == GHOSTTY_KEY_ACTION_RELEASE as u32 { RESPONSE_LIMIT } else { 0 })
                }
            },
        );
        let modifier = matches!(
            key,
            GHOSTTY_KEY_ALT_LEFT
                | GHOSTTY_KEY_ALT_RIGHT
                | GHOSTTY_KEY_CONTROL_LEFT
                | GHOSTTY_KEY_CONTROL_RIGHT
                | GHOSTTY_KEY_META_LEFT
                | GHOSTTY_KEY_META_RIGHT
                | GHOSTTY_KEY_SHIFT_LEFT
                | GHOSTTY_KEY_SHIFT_RIGHT
                | GHOSTTY_KEY_CAPS_LOCK
                | GHOSTTY_KEY_NUM_LOCK
                | GHOSTTY_KEY_SCROLL_LOCK
        );
        if follow_view && rc == 1 && had_bytes && !modifier && action != GHOSTTY_KEY_ACTION_RELEASE as u32 {
            let active=term_get::<bool>(self.term,GHOSTTY_TERMINAL_DATA_VIEWPORT_ACTIVE);
            self.follow_key_viewport(active);
        }
        if rc == 1 && had_bytes && action != GHOSTTY_KEY_ACTION_RELEASE as u32 && kitty & 2 != 0 {
            2
        } else {
            rc
        }
    }
}
#[cfg(test)]
mod converter_bench {
    use super::*;
    fn walk(b: &mut Backend, fast: bool) -> Vec<MytermCell> {
        b.update_render().unwrap();
        let r = b.render.as_mut().unwrap();
        let mut colors = GhosttyRenderStateColors::default();
        colors.size = size_of::<GhosttyRenderStateColors>();
        checked(unsafe {
            ghostty_render_state_get(
                r.state,
                GHOSTTY_RENDER_STATE_DATA_COLORS,
                (&mut colors as *mut GhosttyRenderStateColors).cast(),
            )
        })
        .unwrap();
        let mut v = Vec::with_capacity((b.size.cols * b.size.rows) as usize);
        checked(unsafe {
            ghostty_render_state_get(
                r.state,
                GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
                (&mut r.rows as *mut GhosttyRenderStateRowIterator).cast(),
            )
        })
        .unwrap();
        while unsafe { ghostty_render_state_row_iterator_next(r.rows) } {
            checked(unsafe {
                ghostty_render_state_row_get(
                    r.rows,
                    GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                    (&mut r.cells as *mut GhosttyRenderStateRowCells).cast(),
                )
            })
            .unwrap();
            while unsafe { ghostty_render_state_row_cells_next(r.cells) } {
                let cell = if fast {
                    read_cell(r, &colors)
                } else {
                    read_cell_full(
                        r,
                        &colors,
                        r.cell::<GhosttyCell>(GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW)
                            .unwrap(),
                    )
                };
                v.push(cell);
            }
            let row = out::<GhosttyRow>(|p| unsafe {
                ghostty_render_state_row_get(r.rows, GHOSTTY_RENDER_STATE_ROW_DATA_RAW, p)
            })
            .unwrap();
            let wrapped =
                out::<bool>(|p| unsafe { ghostty_row_get(row, GHOSTTY_ROW_DATA_WRAP, p) }).unwrap();
            if wrapped {
                v.last_mut().unwrap().flags |= 256;
            }
        }
        v
    }
    #[test]
    fn default_beam_respects_application_cursor_shapes() {
        let size = Size::new(80, 24).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        let mut b = Backend::new(size, 0, shared).unwrap();
        let mut cells = vec![MytermCell::default(); 80 * 24];
        let mut m = MytermSnapshot::default();
        let mut shape = |b: &mut Backend| {
            unsafe { b.snapshot(cells.as_mut_ptr(), cells.len(), &mut m) };
            m.cursor_shape
        };
        assert_eq!(shape(&mut b), 3, "new shell defaults to a beam");
        b.write(b"\x1b[2 q");
        assert_eq!(shape(&mut b), 1, "application block cursor");
        b.write(b"\x1b[4 q");
        assert_eq!(shape(&mut b), 2, "application underline cursor");
        b.write(b"\x1b[6 q");
        assert_eq!(shape(&mut b), 3, "application beam cursor");
        b.write(b"\x1b[2 q\x1b[0 q");
        assert_eq!(shape(&mut b), 3, "DECSCUSR reset restores beam");
        b.write(b"\x1b[?1049h\x1b[2 q");
        assert_eq!(shape(&mut b), 1, "alternate screen app may choose block");
        b.write(b"\x1b[?1049l\x1b[0 q");
        assert_eq!(shape(&mut b), 3, "application reset restores beam");
        b.write(b"\x1b[2 q\x1bc");
        assert_eq!(
            shape(&mut b),
            3,
            "full terminal reset restores configured beam"
        );
    }
    #[test]
    fn stationary_osc_cursor_color_is_optional_and_does_not_dirty_text() {
        let size = Size::new(80, 25).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        let mut b = Backend::new(size, 0, shared).unwrap();
        let mut cells = vec![MytermCell::default(); 80 * 25];
        let mut m = MytermSnapshot::default();
        let mut damage = [0u64; 4];
        let mut spans = [MytermDamageSpan::default(); 256];
        let snapshot = |b: &mut Backend, cells: &mut Vec<MytermCell>, m: &mut MytermSnapshot,
                        damage: &mut [u64; 4], spans: &mut [MytermDamageSpan; 256], force| {
            assert_eq!(unsafe { b.snapshot_detail(cells.as_mut_ptr(), cells.len(), m,
                damage.as_mut_ptr(), spans.as_mut_ptr(), force) }, cells.len());
        };
        b.write(b"\x1b[3;3H\x1b[6 q");
        snapshot(&mut b, &mut cells, &mut m, &mut damage, &mut spans, true);
        let initial = (m.cursor_col, m.cursor_row, m.cursor_shape);
        assert_eq!(initial, (2, 2, 3));
        assert_eq!(m.cursor_color, 0);
        let prior = cells.clone();
        for (sequence, expected) in [
            (b"\x1b]12;#ff1234\x07".as_slice(), crate::MYTERM_CURSOR_COLOR_EXPLICIT | 0xff1234),
            (b"\x1b]12;#000000\x1b\\".as_slice(), crate::MYTERM_CURSOR_COLOR_EXPLICIT),
            (b"\x1b]112\x07".as_slice(), 0),
        ] {
            // Exercise the real incremental render state, keeping the
            // cursor perfectly stationary and all text cells identical.
            b.write(sequence);
            snapshot(&mut b, &mut cells, &mut m, &mut damage, &mut spans, false);
            assert_eq!((m.cursor_col, m.cursor_row, m.cursor_shape), initial);
            assert_eq!(m.cursor_color, expected);
            assert_eq!(cells, prior);
            assert!(spans.iter().all(|span| span.first >= span.last));
        }
    }
    #[test]
    #[ignore = "diagnostic release benchmark"]
    fn scrollback_snapshot_cpu() {
        fn cpu() -> u64 {
            let mut t = libc::timespec {tv_sec: 0, tv_nsec: 0};
            assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) }, 0);
            t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
        }
        for (name, prefix) in [("plain", ""), ("styled", "\x1b[32m"), ("mixed", "\x1b[31merror\x1b[0m 漢é ")] {
            let size = Size::new(160, 50).unwrap();
            let shared = Arc::new(Shared::new(size).unwrap());
            let mut b = Backend::new(size, 10000, shared).unwrap();
            let mut cells = vec![MytermCell::default(); 8000];
            let mut meta = MytermSnapshot::default();
            let mut mask = [0u64; 4];
            let mut spans = [MytermDamageSpan::default(); 256];
            let line = format!("{prefix}{}\r\n", "server logs /jobs/3251 completed 100% ".repeat(3));
            let block = line.repeat(100);
            for _ in 0..250 { b.write(block.as_bytes()); }
            let start = cpu();
            for i in 0..400 {
                b.scroll(Some(17));
                unsafe { b.snapshot_detail(cells.as_mut_ptr(), cells.len(), &mut meta,
                    mask.as_mut_ptr(), spans.as_mut_ptr(), i==0); }
            }
            let elapsed = cpu()-start;
            assert_eq!(meta.display_offset, 6800);
            assert_eq!(cells, walk(&mut b, false));
            eprintln!("{name} scroll_cpu_us={} history={}", elapsed/1000, meta.history_size);
        }
    }
    #[test]
    fn styled_runs_match_reference_across_history_and_palette_changes() {
        let size = Size::new(160, 50).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        let mut b = Backend::new(size, 10000, shared).unwrap();
        let mut cells = vec![MytermCell::default(); 8000];
        let mut meta = MytermSnapshot::default();
        let mut mask = [0u64; 4];
        let mut spans = [MytermDamageSpan::default(); 256];
        // Force page changes and reuse style IDs with different colors.
        for row in 0..1200 {
            let color = row % 256;
            let style = ["1;31", "2;32", "3;4;7", "8;33", "9;34", "0"][row % 6];
            let line = format!("\x1b[0;{style};48;2;{color};3;4m ABC 9xy abc\x1b[0;38;5;{color}mHi éè 漢 z! \x1b[0m\r\n");
            b.write(line.as_bytes());
        }
        for i in 0..32 {
            if i == 7 { b.write(b"\x1b]4;2;#122456\x07\x1b[?5h"); }
            if i == 19 { b.write(b"\x1b[?5l"); }
            b.scroll(Some(31));
            unsafe { b.snapshot_detail(cells.as_mut_ptr(), cells.len(), &mut meta,
                mask.as_mut_ptr(), spans.as_mut_ptr(), i == 0); }
            let reference = walk(&mut b, false);
            for (index, (actual, expected)) in cells.iter().zip(&reference).enumerate() {
                assert_eq!(actual, expected, "scroll {i}, cell {index}");
            }
        }
    }

    #[test]
    fn plain_cell_collisions_preserve_style_clusters_and_palette_changes() {
        let size = Size::new(160, 50).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        let mut b = Backend::new(size, 10000, shared).unwrap();
        let mut cells = vec![MytermCell::default(); 8000];
        // More distinct raw values than slots. Repeated base letters carry
        // different combining marks, which live outside the raw cell.
        let ascii: String = (' '..='~').collect();
        for row in 0..100 {
            let accent = if row % 2 == 0 { '́' } else { '̀' };
            b.write(format!("{ascii} {ascii:.12} 漢 e{accent} é è \x1b[3{}mstyled\x1b[0m\r\n", row%8).as_bytes());
        }
        for sequence in ["", "\x1b]10;#11aa44\x07", "\x1b]11;#224466\x07", "\x1b[?5h"] {
            b.write(sequence.as_bytes());
            b.scroll(Some(5));
            unsafe { b.snapshot(cells.as_mut_ptr(), cells.len(), ptr::null_mut()); }
            assert_eq!(cells, walk(&mut b, false));
        }
    }

    #[test]
    fn fast_converter_matches_reference() {
        let size = Size::new(200, 50).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        let mut b = Backend::new(size, 0, shared).unwrap();
        b.write("abc\r\n\x1b[31mred\x1b[0m\x1b[7minverse\x1b[0m 漢 é\x1b[48;2;1;2;3m \x1b[0m\x1b[8mhidden\x1b[0m".as_bytes());
        for sequence in [
            b"".as_slice(),
            b"\x1b[?5h".as_slice(),
            b"\x1b[?5l".as_slice(),
        ] {
            b.write(sequence);
            let mut fast = vec![MytermCell::default(); (size.cols * size.rows) as usize];
            unsafe {
                b.snapshot(fast.as_mut_ptr(), fast.len(), ptr::null_mut());
            }
            let reference = walk(&mut b, false);
            assert_eq!(fast.len(), reference.len());
            for (a, b) in fast.iter().zip(&reference) {
                assert_eq!(
                    (a.ch, a.fg, a.bg, a.flags, a.combining),
                    (b.ch, b.fg, b.bg, b.flags, b.combining),
                    "{a:?} != {b:?}"
                )
            }
        }
        // Dense text, styled backgrounds and long graphemes force both the
        // row fast path and exact complex-cell fallback in the same viewport.
        for y in 0..45 {
            b.write(b"\x1b[0m");
            let plain = vec![b'a' + (y % 26) as u8; 180];
            b.write(&plain);
            b.write("漢é\x1b[48;2;10;20;30m \x1b[0m\r\n".as_bytes());
        }
        let reference = walk(&mut b, false);
        let mut dense = vec![MytermCell::default(); (size.cols * size.rows) as usize];
        unsafe {
            b.snapshot(dense.as_mut_ptr(), dense.len(), ptr::null_mut());
        }
        for (a, b) in dense.iter().zip(reference.iter()) {
            assert_eq!(
                (a.ch, a.fg, a.bg, a.flags, a.combining),
                (b.ch, b.fg, b.bg, b.flags, b.combining)
            );
        }
        // Return to sparse viewport for the original benchmark.
        b.write(b"\x1b[2J\x1b[Habc");
        let mut times = [Vec::new(), Vec::new()];
        for k in 0..6 {
            for fast in [k % 2 == 0, k % 2 != 0] {
                let start = Instant::now();
                for _ in 0..100 {
                    if fast {
                        let mut cells =
                            vec![MytermCell::default(); (size.cols * size.rows) as usize];
                        unsafe {
                            b.snapshot(cells.as_mut_ptr(), cells.len(), ptr::null_mut());
                        }
                        std::hint::black_box(cells);
                    } else {
                        std::hint::black_box(walk(&mut b, false));
                    }
                }
                times[fast as usize].push(start.elapsed());
            }
        }
        for t in &mut times {
            t.sort();
        }
        eprintln!(
            "sparse 200x50/full 100 traversals median={:?} optimized={:?}",
            times[0][3], times[1][3]
        );
    }
}

impl Backend {
    pub fn kitty_keyboard(&self) -> u32 {
        term_get::<u8>(self.term, GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS).unwrap_or(0) as u32
    }
}

#[cfg(test)]
mod keyboard_tests {
    use super::*;
    fn backend() -> Backend {
        let size = Size::new(80, 25).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        Backend::new(size, 0, shared).unwrap()
    }
    #[test]
    fn exact_spans_keep_old_and_new_ligature_runs(){
        let cell=|ch|MytermCell{ch,fg:0xffffff,..Default::default()};
        let old=[0,b'a' as u32,b'b' as u32,b'c' as u32,0,b'd' as u32,b'e' as u32,0,0];
        let mut next=old;next[2]=0;next[4]=b'x' as u32;
        let mut span=RowDamage::new(old.len() as u16);for i in 0..old.len(){span.cell(i as u16,cell(old[i]),cell(next[i]));}
        assert_eq!(span.finish(&next.map(cell)),MytermDamageSpan{first:1,last:7});
        let mut unchanged=RowDamage::new(9);for i in 0..old.len(){unchanged.cell(i as u16,cell(old[i]),cell(old[i]));}assert_eq!(unchanged.finish(&old.map(cell)),MytermDamageSpan::default());
    }
    #[test]
    fn row_damage_matches_reference_shaping_ranges() {
        // Independent reference: extend each changed cell through both old
        // and new shaping runs, as opposed to scanning only the boundaries.
        fn reference(old: &[MytermCell], new: &[MytermCell], suffix: &[bool]) -> MytermDamageSpan {
            let mut span = MytermDamageSpan { first: old.len() as u16, last: 0 };
            for i in 0..old.len() {
                if old[i] == new[i] && !suffix[i] { continue; }
                span.first = span.first.min(i as u16);
                span.last = span.last.max(i as u16 + 1);
                for row in [old, new] {
                    if !ascii_cell(row[i]) { continue; }
                    let mut lo = i;
                    let mut hi = i + 1;
                    while lo != 0 && ascii_cell(row[lo - 1]) { lo -= 1; }
                    while hi < row.len() && ascii_cell(row[hi]) { hi += 1; }
                    span.first = span.first.min(lo as u16);
                    span.last = span.last.max(hi as u16);
                }
            }
            if span.last == 0 { MytermDamageSpan::default() } else { span }
        }
        fn check(old: &[MytermCell], new: &[MytermCell], suffix: &[bool]) {
            let mut output = old.to_vec();
            let mut damage = RowDamage::new(old.len() as u16);
            for i in 0..old.len() {
                let changed = damage.cell_with_suffix(i as u16, output[i], new[i], suffix[i]);
                assert_eq!(changed, old[i] != new[i] || suffix[i]);
                if changed { output[i] = new[i]; }
            }
            assert_eq!(output, new);
            assert_eq!(damage.finish(&output), reference(old, new, suffix));
        }
        fn cell(x: usize) -> MytermCell {
            let mut c = MytermCell::default();
            match x % 10 {
                0 => {},
                1 => c.ch = 65,
                2 => c.ch = 90,
                3 => { c.ch = 65; c.flags = 48; },
                4 => { c.ch = 65; c.flags = OVERFLOW; },
                5 => { c.ch = 65; c.combining[0] = 769; },
                6 => c.ch = 0x4e00,
                7 => { c.ch = 65; c.fg = 255; },
                8 => { c.ch = 65; c.combining[1] = 98; },
                9 => { c.ch = 65; c.flags = 256; },
                _ => unreachable!(),
            }
            c
        }
        for n in 0..=4 {
            for mut k in 0..16usize.pow(n as u32) {
                let mut old = Vec::with_capacity(n);
                let mut new = Vec::with_capacity(n);
                let mut suffix = vec![false; n];
                for item in &mut suffix {
                    let q = k % 16; k /= 16;
                    old.push(cell(q / 4)); new.push(cell(q % 4));
                    *item = q == 5;
                }
                check(&old, &new, &suffix);
            }
        }
        fn random(seed: &mut u64) -> u64 {
            *seed ^= *seed << 13; *seed ^= *seed >> 7; *seed ^= *seed << 17; *seed
        }
        let mut seed = 0x299a27b381ab4ac3;
        for n in (0..20000).map(|i| i % 513) {
            let mut old = Vec::with_capacity(n);
            let mut new = Vec::with_capacity(n);
            let mut suffix = Vec::with_capacity(n);
            for _ in 0..n {
                let v = cell(random(&mut seed) as usize);
                old.push(v);
                new.push(if random(&mut seed) % 11 == 0 { cell(random(&mut seed) as usize) } else { v });
                suffix.push(random(&mut seed) % 31 == 0);
            }
            check(&old, &new, &suffix);
        }
        for n in [2, 80, 512] {
            let old = vec![cell(1); n];
            let mut new = old.clone();
            let suffix = vec![false; n];
            check(&old, &new, &suffix);
            new[0] = cell(6); new[n - 1] = cell(5);
            check(&old, &new, &suffix);
            check(&new, &vec![cell(2); n], &suffix);
        }
    }
    #[test]
    fn authoritative_background_and_sparse_snapshot_columns(){
        let mut b=backend();let mut cells=vec![MytermCell::default();80*25];let mut m=MytermSnapshot::default();let mut damage=[0;4];let mut spans=[MytermDamageSpan::default();256];
        let mut snap=|b:&mut Backend,force|{unsafe{b.snapshot_detail(cells.as_mut_ptr(),cells.len(),&mut m,damage.as_mut_ptr(),spans.as_mut_ptr(),force);}let mut full=vec![MytermCell::default();cells.len()];let mut check=MytermSnapshot::default();unsafe{b.snapshot(full.as_mut_ptr(),full.len(),&mut check);}assert_eq!(cells,full);assert_eq!(m.default_bg,check.default_bg);(m,spans)};
        snap(&mut b,true);b.write(b"\x1b[4;10Hhello");let (_,r)=snap(&mut b,false);assert_eq!(r[3],MytermDamageSpan{first:9,last:14});
        b.write(b"\x1b[4;10Hhello");let (_,same)=snap(&mut b,false);assert_eq!(same[3],MytermDamageSpan::default());
        b.write(b"\x1b[48;2;9;8;7m\x1b[2J");snap(&mut b,false);b.write(b"\x1b]11;#112233\x07");let (changed,_)=snap(&mut b,false);assert_eq!(changed.default_bg,0x112233);
    }
    #[test]
    fn incremental_viewport_matches_full_snapshot_and_reports_sparse_damage() {
        let mut b = backend();
        let mut cells = vec![MytermCell::default(); 80 * 25];
        let mut meta = MytermSnapshot::default();
        let mut damage = [0u64; 4];
        let update = |b: &mut Backend,
                      cells: &mut Vec<MytermCell>,
                      meta: &mut MytermSnapshot,
                      damage: &mut [u64; 4],
                      force| {
            let cap = cells.len();
            unsafe { b.snapshot_rows(cells.as_mut_ptr(), cap, meta, damage.as_mut_ptr(), force) };
            let mut full = vec![MytermCell::default(); cap];
            let mut full_meta = MytermSnapshot::default();
            unsafe { b.snapshot(full.as_mut_ptr(), cap, &mut full_meta) };
            assert!(
                cells.iter().zip(&full).all(|(a, b)| a == b),
                "first mismatch: {:?}",
                cells
                    .iter()
                    .zip(&full)
                    .enumerate()
                    .find(|(_, (a, b))| a != b)
            );
            assert_eq!(meta.cursor_col, full_meta.cursor_col);
            assert_eq!(meta.cursor_row, full_meta.cursor_row);
        };
        update(&mut b, &mut cells, &mut meta, &mut damage, true);
        assert_eq!(damage[0].count_ones(), 25);
        update(&mut b, &mut cells, &mut meta, &mut damage, false);
        assert_eq!(damage, [0; 4]);
        b.write(b"\x1b[4;10Hhello");
        update(&mut b, &mut cells, &mut meta, &mut damage, false);
        assert_ne!(damage[0] & (1 << 3), 0);
        assert!(damage[0].count_ones() < 25, "{damage:?}");
        b.write(b"\x1b]22;pointer\x07");
        update(&mut b, &mut cells, &mut meta, &mut damage, false);
        assert_eq!(damage, [0; 4]);
        assert_eq!(meta.mouse_shape, GHOSTTY_MOUSE_SHAPE_POINTER);
        b.write(b"\x1b[2J\x1b[8;1Hwide: \xe6\xbc\xa2\x1b[1;31m red\x1b[0m");
        update(&mut b, &mut cells, &mut meta, &mut damage, false);
        b.write(b"\x1b]11;#112233\x07");
        update(&mut b, &mut cells, &mut meta, &mut damage, false);
        for _ in 0..30 {
            b.write(b"line\r\n");
        }
        update(&mut b, &mut cells, &mut meta, &mut damage, false);
    }
    #[test]
    fn mouse_encoder_follows_live_tracking_formats_and_deduplicates() {
        let mut b = backend();
        let event = |b: &mut Backend, action, button, mods, pressed, x, y| {
            let rc = b.mouse_input(action, button, mods, pressed, x, y, 10, 20);
            assert!(rc >= 0);
            mutex(&b.shared.commands)
                .input
                .drain(..)
                .collect::<Vec<u8>>()
        };
        assert!(event(&mut b, 0, 1, 0, true, 41., 101.).is_empty());
        b.write(b"\x1b[?1000h\x1b[?1006h");
        assert_eq!(event(&mut b, 0, 2, 2, true, 41., 101.), b"\x1b[<18;5;6M");
        assert!(event(&mut b, 2, 2, 0, true, 51., 101.).is_empty());
        assert_eq!(event(&mut b, 1, 2, 0, false, 51., 101.), b"\x1b[<2;6;6m");
        b.write(b"\x1b[?1002h");
        assert!(event(&mut b, 2, 0, 0, false, 41., 101.).is_empty());
        assert_eq!(event(&mut b, 0, 1, 1, true, 41., 101.), b"\x1b[<4;5;6M");
        assert!(event(&mut b, 2, 1, 1, true, 42., 102.).is_empty());
        assert_eq!(event(&mut b, 2, 1, 0, true, 51., 101.), b"\x1b[<32;6;6M");
        assert_eq!(event(&mut b, 1, 1, 0, false, 51., 101.), b"\x1b[<0;6;6m");
        b.write(b"\x1b[?1003h");
        assert_eq!(event(&mut b, 2, 0, 0, false, 41., 101.), b"\x1b[<35;5;6M");
        assert!(event(&mut b, 2, 0, 0, false, 42., 101.).is_empty());
        assert_eq!(event(&mut b, 0, 6, 2, true, 41., 101.), b"\x1b[<82;5;6M");
        b.write(b"\x1b[?1016h");
        let a = event(&mut b, 2, 0, 0, false, 41., 101.);
        let other = event(&mut b, 2, 0, 0, false, 42., 101.);
        assert!(!a.is_empty() && !other.is_empty() && a != other);
        b.write(b"\x1b[?1016l\x1b[?1006l\x1b[?9h");
        assert_eq!(event(&mut b, 0, 1, 1, true, 41., 101.), b"\x1b[M %&");
        assert!(event(&mut b, 1, 1, 0, false, 41., 101.).is_empty());
        assert!(event(&mut b, 2, 1, 0, true, 51., 101.).is_empty());
        b.write(b"\x1b[?9l\x1b[?1000h\x1b[?1015h");
        assert_eq!(event(&mut b, 0, 1, 0, true, 41., 101.), b"\x1b[32;5;6M");
        b.write(b"\x1b[?1015l\x1b[?1005h");
        assert_eq!(event(&mut b, 0, 1, 0, true, 41., 101.), b"\x1b[M %&");
    }
    #[test]
    fn held_key_release_encoder_fits_reserved_slot() {
        let size=Size::new(8,4).unwrap();
        let shared=Arc::new(Shared::new(size).unwrap());
        let mut b=Backend::new(size,100,shared.clone()).unwrap();
        let mut max=0;
        // All event-report combinations, all physical enums, full modifier
        // masks and maximum Unicode base. Releases have no associated text.
        for flags in 1..32 {
            if flags&2==0 { continue; }
            b.write(format!("\x1b[>{flags}u").as_bytes());
            for key in 1..=GHOSTTY_KEY_PASTE {
                for mods in [0,1,2,4,8,16,32,63,1023] {
                    for base in [0,'a' as u32,0x10ffff] {
                        assert_eq!(b.key_input(0,key,mods,0,base,b""),1);
                        let n=mutex(&shared.commands).input.drain(..).count();
                        assert!(n<=crate::KEY_RELEASE_BYTES,"release exceeded bound: {key} {mods} {base} {flags} {n}");
                        max=max.max(n);
                    }
                }
            }
            b.write(b"\x1b[<u");
        }
        assert!(max>0);
        eprintln!("maximum observed release length: {max}");
    }

    #[test]
    fn key_admission_does_not_republish_unchanged_active_viewport(){
        let size=Size::new(8,4).unwrap();
        let shared=Arc::new(Shared::new(size).unwrap());
        let mut b=Backend::new(size,100,shared.clone()).unwrap();
        let active=|b:&Backend|term_get::<bool>(b.term,GHOSTTY_TERMINAL_DATA_VIEWPORT_ACTIVE);
        let take=||mutex(&shared.commands).input.drain(..).collect::<Vec<u8>>();
        let wake_count=|wake:&crate::Wake|{
            let mut n=0u64;
            let r=unsafe{libc::read(wake.fd(),(&mut n as *mut u64).cast(),8)};
            if r==8 {n}else{
                assert_eq!(std::io::Error::last_os_error().kind(),std::io::ErrorKind::WouldBlock);
                0
            }
        };
        let drain=||{shared.drain_ready();shared.command.drain();};
        b.write(b"abc");
        let mut cells=vec![MytermCell::default();32];
        let mut meta=MytermSnapshot::default();
        assert_eq!(unsafe{b.snapshot(cells.as_mut_ptr(),cells.len(),&mut meta)},32);
        let before=cells.clone();
        drain();
        assert_eq!(active(&b),Some(true));
        for action in [1,2]{
            let generation=b.generation;
            assert_eq!(b.key_input(action,GHOSTTY_KEY_A as u32,0,0,'a' as u32,b"a"),1);
            assert_eq!(take(),b"a");
            // Consume both eventfds once before the assertion, so the
            // baseline records the actual speculative frame and duplicate
            // command wake rather than failing on generation alone.
            let observed=(b.generation==generation,wake_count(&shared.ready),wake_count(&shared.command));
            assert_eq!(observed,(true,0,1),"admitted live-bottom key republished before PTY output");
        }
        let mut after=MytermSnapshot::default();
        assert_eq!(unsafe{b.snapshot(cells.as_mut_ptr(),cells.len(),&mut after)},32);
        assert_eq!(cells,before);
        assert_eq!((after.cursor_row,after.cursor_col,after.cursor_shape,after.cursor_color),
                   (meta.cursor_row,meta.cursor_col,meta.cursor_shape,meta.cursor_color));
        // Legacy modifier/release don't return viewport to bottom or publish.
        drain();let generation=b.generation;
        assert_eq!(b.key_input(1,GHOSTTY_KEY_SHIFT_LEFT as u32,1,0,0,b""),1);
        assert_eq!(b.key_input(0,GHOSTTY_KEY_A as u32,0,0,'a' as u32,b""),1);
        assert!(take().is_empty());assert_eq!(b.generation,generation);
        assert_eq!(wake_count(&shared.ready),0);assert_eq!(wake_count(&shared.command),0);
        // Kitty event reporting must keep exact encoded input and no visual
        // work until the application echoes or otherwise changes the model.
        b.write(b"\x1b[>3u");drain();
        let generation=b.generation;
        assert_eq!(b.key_input(2,GHOSTTY_KEY_C as u32,2,0,'c' as u32,b"c"),2);
        assert_eq!(take(),b"\x1b[99;5:2u");
        assert_eq!(b.generation,generation);assert_eq!(wake_count(&shared.ready),0);
        assert_eq!(wake_count(&shared.command),1);
        assert_eq!(b.key_input(0,GHOSTTY_KEY_C as u32,2,0,'c' as u32,b""),1);
        assert_eq!(take(),b"\x1b[99;5:3u");
        assert_eq!(b.generation,generation);assert_eq!(wake_count(&shared.ready),0);
        assert_eq!(wake_count(&shared.command),1);
        b.write(b"\x1b[<u");
        // Numeric offset zero is not proof of follow mode. A native .top
        // anchor can overlap the active screen before any history exists.
        let mut scroll:GhosttyTerminalScrollViewport=unsafe{std::mem::zeroed()};
        scroll.tag=GHOSTTY_TERMINAL_SCROLL_VIEWPORT_TOP;
        assert_eq!(unsafe{ghostty_terminal_scroll_viewport(b.term,scroll)},GHOSTTY_SUCCESS);
        assert_eq!(b.display_offset(),0);assert_eq!(active(&b),Some(false));
        drain();let generation=b.generation;
        assert_eq!(b.key_input(1,GHOSTTY_KEY_B as u32,0,0,'b' as u32,b"b"),1);
        assert_eq!(take(),b"b");assert_eq!(active(&b),Some(true));
        assert_ne!(b.generation,generation);assert!(wake_count(&shared.ready)>0);
        for _ in 0..10{b.write(b"row\r\n");}
        b.scroll(Some(3));assert!(b.display_offset()>0);assert_eq!(active(&b),Some(false));
        drain();let generation=b.generation;
        // Rejected input must leave the deliberately scrolled viewport.
        assert!(shared.enqueue(&vec![b'x';crate::INPUT_LIMIT],0));drain();
        assert_eq!(b.key_input(1,GHOSTTY_KEY_A as u32,0,0,'a' as u32,b"a"),0);
        assert_eq!(take().len(),crate::INPUT_LIMIT);
        assert_eq!(active(&b),Some(false));assert_eq!(b.generation,generation);
        assert_eq!(wake_count(&shared.ready),0);
        assert_eq!(b.key_input(2,GHOSTTY_KEY_A as u32,0,0,'a' as u32,b"a"),1);
        assert_eq!(take(),b"a");assert_eq!(active(&b),Some(true));assert_eq!(b.display_offset(),0);
        assert_ne!(b.generation,generation);assert!(wake_count(&shared.ready)>0);
        // PTY output remains independently ready; the bottom no-op only
        // eliminates a speculative frame, not the actual text update.
        drain();let generation=b.generation;
        assert!(b.write(b"visible echo"));shared.signal_render();
        assert_ne!(b.generation,generation);assert!(wake_count(&shared.ready)>0);
    }
    #[test]
    fn key_follow_failed_active_query_conservatively_normalizes_viewport(){
        let mut b=backend();
        // The native query failure is injected at the exact production
        // policy seam, never by corrupting a real terminal pointer.
        let before=b.generation;
        b.shared.drain_ready();b.shared.command.drain();
        b.follow_key_viewport(None);
        assert_ne!(b.generation,before);
        assert_eq!(term_get::<bool>(b.term,GHOSTTY_TERMINAL_DATA_VIEWPORT_ACTIVE),Some(true));
        let mut fd=libc::pollfd{fd:b.shared.ready.fd(),events:libc::POLLIN,revents:0};
        assert_eq!(unsafe{libc::poll(&mut fd,1,0)},1);
    }
    #[test]
    fn key_encoder_follows_real_terminal_modes() {
        let mut b = backend();
        let take = |b: &Backend| {
            mutex(&b.shared.commands)
                .input
                .drain(..)
                .collect::<Vec<u8>>()
        };
        assert_eq!(
            b.key_input(1, GHOSTTY_KEY_C as u32, 2, 0, 'c' as u32, b"c"),
            1
        );
        assert_eq!(take(&b), b"\x03");
        assert_eq!(
            b.key_input(1, GHOSTTY_KEY_A as u32, 1, 1, 'a' as u32, b"A"),
            1
        );
        assert_eq!(take(&b), b"A");
        b.write(b"\x1b[?1h");
        assert_eq!(b.key_input(1, GHOSTTY_KEY_ARROW_UP as u32, 0, 0, 0, b""), 1);
        assert_eq!(take(&b), b"\x1bOA");
        b.write(b"\x1b[>3u");
        assert_eq!(b.kitty_keyboard(), 3);
        assert_eq!(
            b.key_input(1, GHOSTTY_KEY_C as u32, 2, 0, 'c' as u32, b"c"),
            2
        );
        let press = take(&b);
        assert!(
            press.starts_with(b"\x1b[99;5") && press.ends_with(b"u"),
            "{press:?}"
        );
        assert_eq!(
            b.key_input(2, GHOSTTY_KEY_C as u32, 2, 0, 'c' as u32, b"c"),
            2
        );
        let repeat = take(&b);
        assert!(
            String::from_utf8_lossy(&repeat).contains(":2u"),
            "{repeat:?}"
        );
        assert_eq!(
            b.key_input(0, GHOSTTY_KEY_C as u32, 2, 0, 'c' as u32, b""),
            1
        );
        let release = take(&b);
        assert!(
            String::from_utf8_lossy(&release).contains(":3u"),
            "{release:?}"
        );
        b.write(b"\x1b[<u");
        assert_eq!(b.kitty_keyboard(), 0);
        assert_eq!(
            b.key_input(0, GHOSTTY_KEY_C as u32, 0, 0, 'c' as u32, b""),
            1
        );
        assert!(take(&b).is_empty());
        assert_eq!(
            b.key_input(1, GHOSTTY_KEY_C as u32, 2, 0, 'c' as u32, b"c"),
            1
        );
        assert_eq!(take(&b), b"\x03");
        assert_eq!(
            b.key_input(1, GHOSTTY_KEY_X as u32, 4, 0, 'x' as u32, b"x"),
            1
        );
        assert_eq!(take(&b), b"\x1bx");
    }
}
