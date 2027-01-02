//! Small Linux PTY/event-loop frontend around libghostty-vt's renderer-independent grid.
//! Qt sees only the current viewport and owns its own reusable paint buffer.
mod clipboard_authority;
mod close_guard;
mod ghostty;
mod grapheme_view;
pub use grapheme_view::MytermGraphemes;
#[allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    dead_code,
    unused_imports
)]
mod ghostty_ffi;
mod ghostty_png;
mod protocol_test;
mod retained_history;
pub use ghostty::{MytermImage, MytermMemory};
use std::ffi::c_void;
use std::os::unix::process::ExitStatusExt;
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::VecDeque,
    ffi::{CStr, CString, c_char, c_int},
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::process::CommandExt,
    },
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, TryLockError, Weak,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_COLS: u32 = 512;
const MAX_ROWS: u32 = 256;
const MAX_HISTORY: u32 = 10000;
// Requested history is logical; preserve larger requested histories while
// bounding raw page capacity. Idle compression addresses actual resident bytes.
const HISTORY_CELLS: u32 = 2 * 1024 * 1024;
const INPUT_LIMIT: usize = 64 * 1024;
const IDLE_INPUT_CAPACITY: usize = 4096;
const RESPONSE_LIMIT: usize = 8 * 1024;
// A held Kitty release has no associated text. The pinned encoder has at
// most two u21 decimal fields, the modifiers, event type and CSI delimiters.
// Reserve a conservative 32 bytes per admitted reportable physical key.
const KEY_RELEASE_BYTES: usize = 32;
const KEY_RELEASE_LIMIT: usize = ghostty_ffi::GHOSTTY_KEY_PASTE as usize * KEY_RELEASE_BYTES;
const READ_CHUNK: usize = 16 * 1024;
const UNKNOWN_EXIT: u32 = u32::MAX;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug, PartialEq, Eq)]
pub struct MytermCell {
    pub ch: u32,
    pub fg: u32,
    pub bg: u32,
    pub flags: u32,
    pub combining: [u32; 2],
}

pub const MYTERM_CURSOR_COLOR_EXPLICIT: u32 = 1 << 24;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct MytermSnapshot {
    pub cols: u32,
    pub rows: u32,
    pub cursor_col: u32,
    pub cursor_row: u32,
    pub cursor_shape: u32,
    pub mode: u32,
    pub history_size: u32,
    pub display_offset: u32,
    pub exited: u32,
    pub exit_code: u32,
    pub has_images: u32,
    pub mouse_shape: u32,
    pub default_bg: u32,
    pub selection_state:u32,
    pub selection_visible:u32,
    pub selection_first:u32,
    pub selection_last:u32,
    // Uses the existing alignment slot before generation. Explicit black
    // is representable, while zero preserves the established fallback.
    pub cursor_color:u32,
    pub generation:u64,
}
const _: () = {
    assert!(std::mem::size_of::<MytermSnapshot>() == 80);
    assert!(std::mem::offset_of!(MytermSnapshot, cursor_color) == 68);
    assert!(std::mem::offset_of!(MytermSnapshot, generation) == 72);
};

#[repr(C)]
#[derive(Copy, Clone, Default, Debug, PartialEq, Eq)]
pub struct MytermDamageSpan {
    pub first: u16,
    pub last: u16,
}

// Bounds are sent physical cell pixels; kind 0=unchanged, 1=bounds, 2=full.
#[repr(C)]
#[derive(Copy,Clone,Debug,Default,PartialEq,Eq)]
pub struct MytermImageDamage {
    pub revision:u64,
    pub previous:u64,
    pub x0:i64,pub y0:i64,pub x1:i64,pub y1:i64,
    pub kind:u32,
}

#[derive(Copy, Clone, PartialEq, Eq)]
struct Size {
    cols: u32,
    rows: u32,
}
impl Size {
    fn new(cols: u32, rows: u32) -> Option<Self> {
        (cols >= 2 && cols <= MAX_COLS && rows >= 1 && rows <= MAX_ROWS)
            .then_some(Self { cols, rows })
    }
    fn winsize(self) -> libc::winsize {
        libc::winsize {
            ws_row: self.rows as u16,
            ws_col: self.cols as u16,
            ws_xpixel: (self.cols * 8).min(u16::MAX as u32) as u16,
            ws_ypixel: (self.rows * 16).min(u16::MAX as u32) as u16,
        }
    }
}

fn history_cap(requested: u32, cols: u32) -> usize {
    requested.min(MAX_HISTORY).min(HISTORY_CELLS / cols) as usize
}

fn mutex<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Wake(OwnedFd);
impl Wake {
    fn new() -> io::Result<Self> {
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
        }
    }
    fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
    fn signal(&self) {
        let value: u64 = 1;
        loop {
            let n = unsafe { libc::write(self.fd(), (&value as *const u64).cast(), 8) };
            if n >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                break;
            }
        }
    }
    fn drain(&self) -> u64 {
        let mut value: u64 = 0;
        loop {
            let n = unsafe { libc::read(self.fd(), (&mut value as *mut u64).cast(), 8) };
            if n >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return value;
            }
        }
    }
}

#[derive(Default)]
struct Commands {
    input: VecDeque<u8>,
    frontend: pane_ui::FrontendQueue,
    key_release_reserved: usize,
    input_epoch: u64, // each successful nonempty admission under the queue lock
    resize: Option<Size>,
    pixels_changed: bool,
    closed: bool,
}
impl Commands {
    fn write_input(&mut self, master: &mut impl Write, writable: bool) -> io::Result<()> {
        // A resize queued alongside the idle wake must still run first.
        if !writable && (self.resize.is_some() || self.pixels_changed) {
            return Ok(());
        }
        let (a, b) = self.input.as_slices();
        let bytes = if a.is_empty() { b } else { a };
        if bytes.is_empty() { return Ok(()); }
        match master.write(bytes) {
            Ok(n) => { self.input.drain(..n); }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {
                return Ok(());
            }
            Err(e) => return Err(e),
        }
        // Release large paste storage only after all reserved releases settle.
        if self.input.is_empty() && self.key_release_reserved == 0 && self.input.capacity() > IDLE_INPUT_CAPACITY {
            self.input = VecDeque::new();
        }
        Ok(())
    }

    fn take_resize(&mut self, current: Size) -> Option<Size> {
        // Resolve pixel-only changes after any in-flight grid resize completes.
        let pixels = std::mem::take(&mut self.pixels_changed);
        self.resize.take().or(pixels.then_some(current))
    }
}

#[test]
fn idle_input_wake_respects_resize_and_partial_writes() {
    let size = Size::new(80, 24).unwrap();
    let mut q = Commands { resize: Some(size), ..Commands::default() };
    q.input.extend(b"abc");
    let mut out = [0; 3];
    q.write_input(&mut &mut out[..], false).unwrap();
    assert!(q.take_resize(size) == Some(size));
    q.pixels_changed = true;
    q.write_input(&mut &mut out[..], false).unwrap();
    assert!(q.take_resize(size) == Some(size));
    assert_eq!(out, [0; 3]);
    q.write_input(&mut &mut out[..1], false).unwrap();
    assert_eq!(q.input.len(), 2);
    q.write_input(&mut &mut out[1..], true).unwrap();
    assert_eq!(&out, b"abc");
    assert!(q.input.is_empty());
}

#[test]
fn pixel_refresh_preserves_inflight_grid() {
    let old = Size { cols: 80, rows: 24 };
    let new = Size { cols: 120, rows: 36 };
    let mut q = Commands { resize: Some(new), ..Commands::default() };
    let inflight = q.take_resize(old).unwrap();
    q.pixels_changed = true;
    assert!(q.take_resize(inflight) == Some(new));
    assert!(q.take_resize(new).is_none());
    q.pixels_changed = true;
    q.resize = Some(old);
    assert!(q.take_resize(new) == Some(old));
    assert!(q.take_resize(old).is_none());
}

struct Notice {
    kind: u32, // 1 explicit OSC, 2 BEL (only surfaced for Codex)
    title: String,
    body: String,
}
#[derive(Default)]
struct NoticeQueue {
    pending: VecDeque<Notice>,
    last_bell: Option<Instant>,
    last_window: Option<Instant>,
    window_count: u8,
}
impl NoticeQueue {
    fn push(&mut self, notice: Notice) {
        let now = Instant::now();
        if notice.kind == 2 {
            if self
                .last_bell
                .is_some_and(|t| now.duration_since(t) < Duration::from_secs(3))
            {
                return;
            }
            self.last_bell = Some(now);
        } else {
            if self
                .last_window
                .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(10))
            {
                self.last_window = Some(now);
                self.window_count = 0;
            }
            if self.window_count >= 4 {
                return;
            }
            self.window_count += 1;
        }
        if self.pending.len() == 8 {
            self.pending.pop_front();
        }
        self.pending.push_back(notice);
    }
}
const CLIPBOARD_WRITE_LIMIT:usize=8*1024*1024;
struct PendingClipboard{serial:u64,bytes:Vec<u8>}
static CLIPBOARD_SERIAL:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
fn next_clipboard_serial()->u64{CLIPBOARD_SERIAL.fetch_add(1,Ordering::Relaxed)}
#[derive(Default)]
struct TitleMailbox{value:String,changed:bool}
struct Shared {
    command: Wake,
    ready: Wake,
    dispatch_pending: AtomicU32,
    render_interest: AtomicBool,
    snapshot_waiting: AtomicBool,
    frontend_rejected: AtomicBool,
    frontend_view_scrolled: AtomicBool,
    frontend_view_epoch: AtomicU64,
    // Accepted application pointer clear is independent of viewport movement.
    frontend_pointer_clear: AtomicBool,
    frontend_arm_cancel: AtomicU64,
    frontend_mode: AtomicU32,
    render_release: AtomicU64, // epoch in high bits; low bit is pending release
    commands: Mutex<Commands>,
    size: Mutex<Size>,
    hold: Mutex<Option<Instant>>,
    notices: Mutex<NoticeQueue>,
    clipboard: Mutex<[Option<PendingClipboard>;2]>,
    clipboard_primary:AtomicBool,
    title:Mutex<TitleMailbox>,
    pixels: AtomicU32,
    stop: AtomicBool,
    exited: AtomicBool,
    exit_code: AtomicU32,
    // Set once at PTY exit before publishing exited. The queue cannot keep
    // an abandoned pane alive between compression steps.
    retained_terminal: OnceLock<Weak<Mutex<ghostty::Backend>>>,
    retained_maintenance: AtomicBool,
}
impl Shared {
    fn new(size: Size) -> io::Result<Self> {
        Self::with_primary(size, false)
    }
    fn with_primary(size: Size, primary: bool) -> io::Result<Self> {
        Ok(Self {
            command: Wake::new()?,
            ready: Wake::new()?,
            dispatch_pending: AtomicU32::new(0),
            render_interest: AtomicBool::new(true),
            snapshot_waiting: AtomicBool::new(false),
            frontend_rejected: AtomicBool::new(false),
            frontend_view_scrolled: AtomicBool::new(false),
            frontend_view_epoch: AtomicU64::new(0),
            frontend_pointer_clear: AtomicBool::new(false),
            frontend_arm_cancel: AtomicU64::new(0),
            frontend_mode: AtomicU32::new(0),
            render_release: AtomicU64::new(0),
            commands: Mutex::new(Commands::default()),
            size: Mutex::new(size),
            hold: Mutex::new(None),
            notices: Mutex::new(NoticeQueue::default()),
            clipboard:Mutex::new([None,None]),
            clipboard_primary:AtomicBool::new(primary),
            title:Mutex::new(TitleMailbox::default()),
            pixels: AtomicU32::new((8 << 16) | 16),
            stop: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            exit_code: AtomicU32::new(UNKNOWN_EXIT),
            retained_terminal: OnceLock::new(),
            retained_maintenance: AtomicBool::new(false),
        })
    }
    // The GUI drains all mailboxes together, including on hidden panes.
    // Preserve separate render and mailbox edges with one rearm operation.
    // Snapshot retries and child exits still signal directly.
    const MAILBOX_PENDING: u32 = 1;
    const RENDER_PENDING: u32 = 2;
    fn signal_mailbox(&self) {
        if self.dispatch_pending.fetch_or(Self::MAILBOX_PENDING, Ordering::AcqRel) & Self::MAILBOX_PENDING == 0 {
            self.ready.signal();
        }
    }
    fn signal_render(&self) {
        if self.render_interest.load(Ordering::Acquire)
            && self.dispatch_pending.fetch_or(Self::RENDER_PENDING, Ordering::AcqRel) & Self::RENDER_PENDING == 0
        {
            self.ready.signal();
        }
    }
    fn drain_ready(&self) -> u64 {
        let count = self.ready.drain();
        // Rearm AFTER the read and before dispatch. A racing producer either
        // publishes to this dispatch through the swap or sees false and
        // supplies the next event. Clearing before reading could swallow
        // that next event while leaving the pending bit set indefinitely.
        self.dispatch_pending.swap(0, Ordering::AcqRel);
        count
    }
    fn request_render_release(&self) -> u64 {
        let old = self.render_release.fetch_update(Ordering::AcqRel, Ordering::Acquire,
            |old| Some((old & !1).wrapping_add(2) | 1)).unwrap();
        (old & !1).wrapping_add(2) | 1
    }
    fn cancel_render_release(&self) {
        self.render_release.fetch_and(!1, Ordering::AcqRel);
    }
    fn pending_render_release(&self) -> u64 {
        let token = self.render_release.load(Ordering::Acquire);
        if token & 1 != 0 { token } else { 0 }
    }
    // Caller owns the terminal lock. A newer request or explicit visual
    // admission must not be consumed by an older deferred release.
    fn consume_render_release(&self, token: u64) -> bool {
        token & 1 != 0 && self.render_release.compare_exchange(
            token, token & !1, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
    fn set_render_interest(&self, interested: bool) {
        if interested { self.cancel_render_release(); }
        // Subscribe before publishing a catch-up edge. A concurrent write
        // which observed the old false state is represented by this edge;
        // any future write observes true and publishes its own readiness.
        let was_interested = self.render_interest.swap(interested, Ordering::AcqRel);
        if interested && !was_interested { self.ready.signal(); }
    }
    fn cell_pixels(&self) -> (u32, u32) {
        let p = self.pixels.load(Ordering::Acquire);
        (p >> 16, p & 65535)
    }
    fn enqueue(&self, bytes: &[u8], extra: usize) -> bool {
        self.enqueue_reserving(Cow::Borrowed(bytes), extra, 0)
    }
    fn enqueue_paste(&self, bytes: Vec<u8>) -> bool {
        self.enqueue_reserving(Cow::Owned(bytes), 0, 0)
    }
    fn enqueue_reported_key(&self, bytes: &[u8]) -> bool {
        self.enqueue_reserving(Cow::Borrowed(bytes), 0, KEY_RELEASE_BYTES)
    }
    fn enqueue_reserving(&self, bytes: Cow<'_, [u8]>, extra: usize, reserve: usize) -> bool {
        if self.stop.load(Ordering::Acquire) || self.exited.load(Ordering::Acquire) {
            return false;
        }
        if bytes.is_empty() {
            return true;
        }
        let mut queue = mutex(&self.commands);
        let limit = INPUT_LIMIT + extra;
        if queue.closed || bytes.len() > limit - queue.input.len().min(limit) {
            return false;
        }
        let reserved = queue.key_release_reserved + reserve;
        if reserved > KEY_RELEASE_LIMIT { return false; }
        // Reserve storage at the first successful reported press, not at
        // release time. Ordinary input and responses see only their own
        // byte budget and must leave this capacity available to its owners.
        let required = queue.input.len() + bytes.len() + reserved;
        // The sole PTY consumer subscribes to POLLOUT whenever this
        // FIFO is nonempty. Only a first byte needs a command edge to
        // interrupt a poll whose input-interest snapshot was empty.
        let needs_wake = queue.input.is_empty();
        // A prepared paste already owns contiguous storage. Transfer it
        // only when the FIFO would otherwise grow and no key owns space.
        match bytes {
            Cow::Owned(paste) if needs_wake && reserved == 0
                && required > queue.input.capacity() && required > IDLE_INPUT_CAPACITY
                && paste.capacity() <= limit => queue.input = paste.into(),
            _ => {
                if queue.input.capacity() < required {
                    let target = required.max(queue.input.capacity().saturating_mul(2))
                        .max(1024).min(limit + reserved);
                    let additional = target - queue.input.len();
                    if queue.input.try_reserve_exact(additional).is_err() {
                        return false;
                    }
                }
                queue.input.extend(bytes.iter().copied());
            }
        }
        queue.key_release_reserved = reserved;
        // A wrapping counter invalidates an empty→admitted→drained ABA.
        // Equality could recur only after 2^64 admissions during one scan.
        queue.input_epoch = queue.input_epoch.wrapping_add(1);
        drop(queue);
        if needs_wake { self.command.signal(); }
        true
    }
    fn enqueue_held_key_release(&self, bytes: &[u8]) -> bool {
        if bytes.len() > KEY_RELEASE_BYTES { return false; }
        let mut queue = mutex(&self.commands);
        // Exit/stop retires the recipient and its queue; there is no key
        // owner to notify. Otherwise only an admitted owner may consume a
        // slot, even if the application's mode now encodes no release bytes.
        if queue.closed || self.stop.load(Ordering::Acquire) || self.exited.load(Ordering::Acquire) {
            return true;
        }
        let Some(reserved) = queue.key_release_reserved.checked_sub(KEY_RELEASE_BYTES) else { return false; };
        if queue.input.len() + bytes.len() + reserved > queue.input.capacity() {
            return false;
        }
        queue.key_release_reserved = reserved;
        if bytes.is_empty() {
            if reserved == 0 && queue.input.is_empty() && queue.input.capacity() > IDLE_INPUT_CAPACITY {
                queue.input = VecDeque::new();
            }
            return true;
        }
        let needs_wake = queue.input.is_empty();
        queue.input.extend(bytes.iter().copied());
        queue.input_epoch = queue.input_epoch.wrapping_add(1);
        drop(queue);
        if needs_wake { self.command.signal(); }
        true
    }
    fn queue_resize(&self, size: Size) -> bool {
        let mut queue = mutex(&self.commands);
        if queue.closed || self.stop.load(Ordering::Acquire) {
            return false;
        }
        // The worker takes both fields in one critical section. Only the
        // first pending request needs to wake it, even if the eventfd was
        // already drained before the worker takes the latest geometry.
        let wake = queue.resize.is_none() && !queue.pixels_changed;
        queue.resize = Some(size);
        drop(queue);
        if wake { self.command.signal(); }
        true
    }
    fn close_input_epoch(&self)->Option<u64>{
        // Close admission must not wait on the PTY worker or inspect input
        // bytes. A pending, contended, poisoned or closing queue cannot
        // establish that the shell is idle.
        self.commands.try_lock().ok().and_then(|q|
            (!q.closed&&q.input.is_empty()&&q.frontend.is_empty()).then_some(q.input_epoch))
    }
    fn close_risk_with(&self, snapshot:impl FnOnce()->u32)->u32{
        let retired=||self.exited.load(Ordering::Acquire)||self.stop.load(Ordering::Acquire);
        if retired(){return close_guard::SAFE;}
        let Some(epoch)=self.close_input_epoch()else{
            return if retired(){close_guard::SAFE}else{close_guard::UNKNOWN};
        };
        let mut risk=snapshot();
        // Empty is insufficient: the worker can admit and drain a response
        // while the /proc snapshot is taken. Keep this conservative without
        // holding the queue lock across the scan.
        if risk==close_guard::SAFE&&self.close_input_epoch()!=Some(epoch){risk=close_guard::UNKNOWN;}
        // Already-delivered kernel PTY input can start a job after this
        // observation; no process freeze or extra descriptor is retained.
        if retired(){close_guard::SAFE}else{risk}
    }
    fn close_commands(&self) {
        // Publish closure under the admission lock before releasing storage;
        // callers racing process exit cannot refill the abandoned queue.
        *mutex(&self.commands) = Commands { closed: true, ..Commands::default() };
    }
}

// A pane's PTY worker owns its terminal and child independently of Qt. Keep
// only a count so final application shutdown can allow the normal HUP/KILL
// and reaping path to finish without making every pane close join the worker.
static LIVE_WORKERS: Mutex<usize> = Mutex::new(0);
static WORKERS_CHANGED: Condvar = Condvar::new();
struct WorkerTicket;
impl WorkerTicket {
    fn new() -> Self {
        *mutex(&LIVE_WORKERS) += 1;
        Self
    }
}
impl Drop for WorkerTicket {
    fn drop(&mut self) {
        *mutex(&LIVE_WORKERS) -= 1;
        WORKERS_CHANGED.notify_all();
    }
}

pub struct MytermSession {
    shared: Arc<Shared>,
    terminal: Arc<Mutex<ghostty::Backend>>,
    worker: Option<JoinHandle<()>>,
    shell_pid: u32,
    clipboard_pty_verified: bool,
    close_identity: Option<close_guard::Identity>,
}

// Preserve the OS error and attach the exact setup operation before it
// crosses the C ABI as a user-facing error string. No checks or extra I/O on
// a successful launch, and no allocation in the post-fork callback.
fn pty_error(operation: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{operation}: {error}"))
}

fn spawn_pty(size: Size, cwd: Option<PathBuf>, shell: Option<String>) -> io::Result<(File, Child)> {
    let master_fd = unsafe {
        libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC | libc::O_NONBLOCK)
    };
    if master_fd < 0 {
        return Err(pty_error("Open PTY master", io::Error::last_os_error()));
    }
    let master = unsafe { File::from_raw_fd(master_fd) };
    if unsafe { libc::grantpt(master_fd) } != 0 {
        return Err(pty_error("Grant PTY slave access", io::Error::last_os_error()));
    }
    if unsafe { libc::unlockpt(master_fd) } != 0 {
        return Err(pty_error("Unlock PTY slave", io::Error::last_os_error()));
    }
    let mut name = [0 as c_char; 128];
    let rc = unsafe { libc::ptsname_r(master_fd, name.as_mut_ptr(), name.len()) };
    if rc != 0 {
        return Err(pty_error("Resolve PTY slave path", io::Error::from_raw_os_error(rc)));
    }
    let slave_fd = unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if slave_fd < 0 {
        let error = io::Error::last_os_error();
        let name = unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy();
        return Err(pty_error(&format!("Open PTY slave {name}"), error));
    }
    let slave = unsafe { File::from_raw_fd(slave_fd) };
    let winsize = size.winsize();
    if unsafe { libc::ioctl(master_fd, libc::TIOCSWINSZ, &winsize) } < 0 {
        let error = io::Error::last_os_error();
        return Err(pty_error(&format!("Set initial PTY size {}x{}", size.cols, size.rows), error));
    }
    let shell = shell
        .or_else(|| std::env::var("SHELL").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "/bin/sh".into());
    let mut command = Command::new(&shell);
    command
        .stdin(Stdio::from(slave.try_clone()
            .map_err(|e| pty_error("Duplicate PTY slave for stdin", e))?))
        .stdout(Stdio::from(slave.try_clone()
            .map_err(|e| pty_error("Duplicate PTY slave for stdout", e))?))
        .stderr(Stdio::from(slave))
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("TERM_PROGRAM", "MyTerm")
        .env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
    if let Some(cwd) = cwd.as_ref() {
        command.current_dir(cwd);
    }
    // Only async-signal-safe syscalls after fork: no allocations or locks.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 || libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().map_err(|error| {
        // Command's error can originate in exec, chdir or the controlling
        // terminal setup. Do not guess a failing syscall from ENOENT.
        let directory = cwd.as_deref().map_or_else(
            || "the inherited working directory".to_owned(),
            |path| format!("directory {}", path.display()),
        );
        pty_error(&format!("Launch shell {shell:?} in {directory}"), error)
    })?;
    Ok((master, child))
}

#[test]
fn pty_launch_failure_identifies_shell_and_native_error() {
    let size = Size::new(80, 24).unwrap();
    let missing = "/proc/self/fd/-1";
    // These synthetic paths cannot resolve, and no user file is touched.
    let shell_error = spawn_pty(size, Some("/".into()), Some(missing.into())).unwrap_err();
    let message = shell_error.to_string();
    assert!(message.contains("Launch shell") && message.contains(missing)
        && message.contains("directory /") && message.contains("(os error 2)"), "{message}");
}

#[test]
fn pty_launch_failure_identifies_directory_and_native_error() {
    let size = Size::new(80, 24).unwrap();
    let missing = "/proc/self/fd/-1";
    let cwd_error = spawn_pty(size, Some(missing.into()), Some("/bin/sh".into())).unwrap_err();
    let message = cwd_error.to_string();
    assert!(message.contains("Launch shell") && message.contains("/bin/sh")
        && message.contains(&format!("directory {missing}")) && message.contains("(os error 2)"),
        "{message}");
}

fn pidfd(child: &Child) -> Option<OwnedFd> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0) };
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

fn status_code(status: ExitStatus) -> u32 {
    status
        .code()
        .map(|v| v as u32)
        .or_else(|| status.signal().map(|s| (128 + s) as u32))
        .unwrap_or(UNKNOWN_EXIT)
}

fn shutdown_child(mut child: Child, master: File) -> Option<ExitStatus> {
    let pid = child.id() as libc::pid_t;
    if let Ok(Some(status)) = child.try_wait() {
        return Some(status);
    }
    // Signal only our unreaped session leader's process group (the PTY shell).
    unsafe {
        libc::kill(-pid, libc::SIGHUP);
    }
    drop(master); // HUP to the controlling terminal's foreground process group.
    let deadline = Instant::now() + Duration::from_millis(150);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        thread::sleep(Duration::from_millis(5));
    }
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.kill();
    child.wait().ok()
}

fn publish_exit(shared: &Shared, status: Option<ExitStatus>) {
    shared.exit_code.store(
        status.map(status_code).unwrap_or(UNKNOWN_EXIT),
        Ordering::Release,
    );
    shared.exited.store(true, Ordering::Release);
    shared.ready.signal();
}

// Arm before try_lock; each background terminal owner checks after unlock.
// The request is consumed once, never a timer or a wake on ordinary maintenance.
struct SnapshotUnlockWake<'a>(&'a Shared);
impl Drop for SnapshotUnlockWake<'_> {
    fn drop(&mut self) {
        if self.0.snapshot_waiting.swap(false, Ordering::SeqCst) {
            self.0.signal_render();
        }
    }
}

// Finish an already scheduled cold-history pass on the original PTY
// worker, *after* the shell was reaped and its exit became observable.
// This is best-effort bounded maintenance, not another idle worker. A
// retained visible pane keeps its own Arc; closing it promptly cancels
// the remaining work, including during the worker's bounded retries.
fn compact_retained_history(
    shared: &Shared,
    terminal: Weak<Mutex<ghostty::Backend>>,
) {
    const MAX_SLICES: usize = 256;
    const MAX_TIME: Duration = Duration::from_millis(250);
    let deadline = Instant::now() + MAX_TIME;
    let mut contention = 0;
    for _ in 0..MAX_SLICES {
        if shared.stop.load(Ordering::Acquire) || Instant::now() >= deadline {
            return;
        }
        let Some(terminal) = terminal.upgrade() else {
            return;
        };
        let pending = match terminal.try_lock() {
            Ok(mut term) => {
                if shared.stop.load(Ordering::Acquire) {
                    return;
                }
                contention = 0;
                let pending=term.finish_history_step();
                drop(term);
                drop(SnapshotUnlockWake(shared));
                Some(pending)
            }
            Err(TryLockError::WouldBlock) => None,
            Err(TryLockError::Poisoned(_)) => return,
        };
        // Cold compression itself cannot change visible pixels. Wake Qt
        // only to retry an already armed snapshot request.
        drop(terminal);
        match pending {
            Some(false) => return,
            Some(true) => thread::yield_now(),
            None => {
                // Let an in-flight UI render/resize/copy finish without
                // competing for its lock indefinitely. No idle polling.
                contention += 1;
                if contention >= 4 {
                    return;
                }
                thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

// Close input admission before handing the retained terminal to the UI.
// A pixel command accepted immediately before closure may never have been
// consumed by the PTY loop, so reconcile the current intent in this
// existing final model-lock scope. Later callers see the closed queue.
fn close_worker_render(shared: &Shared, terminal: &Mutex<ghostty::Backend>) {
    // The worker has left its delivery loop. Close admission now, but retain
    // outstanding physical release ownership until PTY/child handles retire.
    mutex(&shared.commands).closed=true;
    let _snapshot_wake = SnapshotUnlockWake(shared);
    let mut term = mutex(terminal);
    term.release_hold();
    if !shared.stop.load(Ordering::Acquire) {
        let _ = term.refresh_cell_pixels();
    }
    let release = shared.pending_render_release();
    if shared.consume_render_release(release) { term.release_render(); }
}

fn worker(
    mut master: File,
    mut child: Child,
    shared: Arc<Shared>,
    terminal: Arc<Mutex<ghostty::Backend>>,
    mut size: Size,
) {
    let pidfd = pidfd(&child);
    let mut read_buf = [0_u8; READ_CHUNK];
    // No periodic idle timer when Linux pidfd is available. Poll only PTY,
    // commands and child exit; synchronized-output timeout follows VT semantics.
    let mut result = None;
    let mut frontend_owners=pane_ui::MytermPaneUi::default();
    'run: loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        let release = shared.pending_render_release();
        if release != 0 {
            let _snapshot_wake = SnapshotUnlockWake(&shared);
            let mut term = mutex(&terminal);
            if shared.consume_render_release(release) { term.release_render(); }
        }
        pane_ui::drain_frontend(&shared,&terminal,&mut frontend_owners);
        let (resize, has_input) = {
            let mut commands = mutex(&shared.commands);
            (commands.take_resize(size), !commands.input.is_empty())
        };
        if let Some(next) = resize {
            let _snapshot_wake = SnapshotUnlockWake(&shared);
            let mut term = mutex(&terminal);
            *mutex(&shared.size) = next;
            if term.resize(next).is_ok() {
                let mut ws = next.winsize();
                let (w, h) = shared.cell_pixels();
                ws.ws_xpixel = (w * next.cols).min(u16::MAX as u32) as u16;
                ws.ws_ypixel = (h * next.rows).min(u16::MAX as u32) as u16;
                unsafe {
                    libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &ws);
                }
                size = next;
                shared.signal_render();
            } else {
                *mutex(&shared.size) = size;
            }
        }
        let timeout = {
            let _snapshot_wake = SnapshotUnlockWake(&shared);
            let term=mutex(&terminal);
            term.deadline()
            .map(|t| {
                let ms = t
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .saturating_add(1);
                ms.min(c_int::MAX as u128) as c_int
            })
            .unwrap_or(if pidfd.is_some() { -1 } else { 100 })
        };
        let timeout=match mutex(&shared.commands).frontend.retry_delay_ms(){
            Some(retry) if timeout<0=>retry,Some(retry)=>timeout.min(retry),None=>timeout,
        };
        let mut fds = [
            libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN | if has_input { libc::POLLOUT } else { 0 },
                revents: 0,
            },
            libc::pollfd {
                fd: shared.command.fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: pidfd.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if ready < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if fds[1].revents != 0 {
            shared.command.drain();
        }
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        // Limit each burst so input, resizing, and shutdown remain responsive.
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            let mut changed = false;
            let mut eof = false;
            for _ in 0..4 {
                match master.read(&mut read_buf) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => {
                        let _snapshot_wake = SnapshotUnlockWake(&shared);
                        let mut term = mutex(&terminal);
                        changed |= term.write(&read_buf[..n]);
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        eof = true;
                        break;
                    }
                }
                if shared.stop.load(Ordering::Acquire) {
                    break;
                }
            }
            if changed {
                shared.signal_render();
            }
            if eof {
                result = child.try_wait().ok().flatten();
                break 'run;
            }
        }
        // An idle poll did not subscribe to POLLOUT. On the first input
        // edge try one O_NONBLOCK write before taking the model lock again.
        // Backlogged input still waits for POLLOUT, even on command wakes.
        let writable = fds[0].revents & libc::POLLOUT != 0;
        if writable || (!has_input && fds[1].revents & libc::POLLIN != 0) {
            if mutex(&shared.commands).write_input(&mut master, writable).is_err() {
                break 'run;
            }
        }
        {
            let _snapshot_wake = SnapshotUnlockWake(&shared);
            mutex(&terminal).run_timeouts();
        }
        if fds[2].revents != 0 || pidfd.is_none() || fds[0].revents & libc::POLLHUP != 0 {
            if let Ok(Some(status)) = child.try_wait() {
                result = Some(status);
                // PTY output produced before exit may still be queued. Drain a
                // bounded burst, never wait on descendants keeping it open.
                for _ in 0..16 {
                    match master.read(&mut read_buf) {
                        Ok(n) if n > 0 => {
                            let _snapshot_wake = SnapshotUnlockWake(&shared);
                            mutex(&terminal).write(&read_buf[..n]);
                        }
                        // A signal interrupted the read, not an empty PTY. Keep the burst bounded.
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        _ => break,
                    }
                }
                break;
            }
        }
    }
    close_worker_render(&shared, &terminal);
    // Do not hold large history/images through child shutdown or an
    // unusually long kernel wait. Only a still-retained pane can upgrade
    // this weak reference during the final one-shot maintenance pass.
    let retained = Arc::downgrade(&terminal);
    drop(terminal);
    if shared.stop.load(Ordering::Acquire) {
        *mutex(&shared.clipboard) = [None, None];
    }
    if result.is_none() {
        result = shutdown_child(child, master);
    } else {
        // Natural exit has already been reaped; release all PTY/child
        // handles before publishing and doing any optional compaction.
        drop(master);
        drop(child);
    }
    drop(pidfd);
    shared.close_commands(); // PTY closed; delivery now irrevocably impossible.
    // Reserve ownership before publishing exit: activity during the bounded
    // final PTY pass must coalesce behind it, not start a second worker.
    let _ = shared.retained_terminal.set(retained.clone());
    shared.retained_maintenance.store(true, Ordering::Release);
    publish_exit(&shared, result);
    if !shared.stop.load(Ordering::Acquire) {
        compact_retained_history(&shared, retained.clone());
    }
    if shared.stop.load(Ordering::Acquire) {
        shared.retained_maintenance.store(false, Ordering::Release);
        return;
    }
    if let Some(terminal) = retained.upgrade() {
        let _snapshot_wake = SnapshotUnlockWake(&shared);
        let mut backend = mutex(&terminal);
        // Consume only the current pending cache-release epoch; visual
        // admission/snapshot can have cancelled an older request.
        let release = shared.pending_render_release();
        if shared.consume_render_release(release) { backend.release_render(); }
        // Serialize the handoff with all later activity admission. A
        // deadline left behind by the bounded pass, or a concurrent UI
        // resize/scroll, must not be lost when the PTY worker returns.
        shared.retained_maintenance.store(false, Ordering::Release);
        if let Some(due) = backend.retained_compression_deadline() {
            retained_history::schedule(&shared, due);
        }
    } else {
        shared.retained_maintenance.store(false, Ordering::Release);
    }
}

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::new("").unwrap());
}
fn fail(message: &str) {
    let safe = message.replace('\0', "?");
    LAST_ERROR.with(|value| *value.borrow_mut() = CString::new(safe).unwrap());
}
unsafe fn optional_string(pointer: *const c_char) -> io::Result<Option<String>> {
    if pointer.is_null() {
        Ok(None)
    } else {
        unsafe { CStr::from_ptr(pointer) }
            .to_str()
            .map(|s| Some(s.to_owned()))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid UTF-8 parameter"))
    }
}

impl MytermSession {
    fn new(
        size: Size,
        history: u32,
        cwd: Option<PathBuf>,
        shell: Option<String>,
        primary: bool,
    ) -> io::Result<Self> {
        // The worker can receive OSC 52 before the constructor returns.
        let shared = Arc::new(Shared::with_primary(size, primary)?);
        let terminal = Arc::new(Mutex::new(ghostty::Backend::new(
            size,
            history,
            shared.clone(),
        )?));
        // Keep child in a guarded slot until the worker is successfully spawned.
        let resources = Arc::new(Mutex::new(Some(spawn_pty(size, cwd, shell)?)));
        let (shell_pid, clipboard_pty_verified, close_identity) = {
            let r = mutex(&resources);
            let (master, child) = r.as_ref().unwrap();
            // spawn() returns after pre_exec setsid/TIOCSCTTY succeeded.
            // Check actual kernel foreground group on our owned PTY before
            // transferring the sole master FD to the PTY worker. No extra FD
            // or periodic /proc polling; WM validates foreground jobs live.
            (child.id(), unsafe { libc::tcgetpgrp(master.as_raw_fd()) } > 0, close_guard::Identity::capture(child.id()))
        };
        let worker_resources = resources.clone();
        let s = shared.clone();
        let t = terminal.clone();
        let ticket = WorkerTicket::new();
        match thread::Builder::new()
            .name("myterm-pty".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                // Drops on normal exit, unwind, or failed thread creation.
                let _ticket = ticket;
                let (master, child) = mutex(&worker_resources).take().expect("owned PTY");
                worker(master, child, s, t, size);
            }) {
            Ok(handle) => Ok(Self {
                shared,
                terminal,
                worker: Some(handle),
                shell_pid,
                clipboard_pty_verified,
                close_identity,
            }),
            Err(error) => {
                if let Some((master, child)) = mutex(&resources).take() {
                    shutdown_child(child, master);
                }
                Err(error)
            }
        }
    }
}
impl MytermSession {
    fn request_stop(&self) {
        if !self.shared.stop.swap(true, Ordering::AcqRel) {
            self.shared.command.signal();
            retained_history::cancel(&self.shared);
        }
    }
}
impl Drop for MytermSession {
    fn drop(&mut self) {
        self.request_stop();
        // Closing widgets happens on the GUI thread. The existing worker
        // owns all of its resources through Arcs and reaps its Child; no new
        // reaper thread or borrowed UI pointer is needed. Joining here would
        // serialize the 150ms HUP grace period per pane and potentially wait
        // indefinitely for a child in uninterruptible kernel sleep.
        drop(self.worker.take());
    }
}

// Linux proc stat: do not split the executable name (may contain spaces or ')').
fn process_groups(pid: u32) -> Option<(u32, u32, u32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<_> = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .take(6)
        .collect();
    Some((
        fields.get(2)?.parse().ok()?,
        fields.get(3)?.parse().ok()?,
        fields.get(5)?.parse().ok()?,
    ))
}
impl MytermSession {
    fn foreground_group(&self) -> Option<u32> {
        if self.shared.exited.load(Ordering::Acquire) {
            return None;
        }
        let (_, session, fg) = process_groups(self.shell_pid)?;
        (session == self.shell_pid && fg != 0).then_some(fg)
    }
}
/// Snapshot close-time risk for an owned PTY session. No process writes,
/// arguments, signals, extra PTY handles, or background polling.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_close_risk(s: *const MytermSession) -> u32 {
    let Some(s) = (unsafe { s.as_ref() }) else { return close_guard::UNKNOWN; };
    s.shared.close_risk_with(||s.close_identity.as_ref().map_or(close_guard::UNKNOWN,close_guard::Identity::risk))
}
// The terminal reports only an owned root child, never arbitrary app PID or
// cached PGID. The compositor authenticates us and checks live tty/foreground
// identity. Zero means no authority (including retired/exited sessions).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_clipboard_shell(s: *const MytermSession) -> u32 {
    let Some(s) = (unsafe { s.as_ref() }) else { return 0; };
    if !s.clipboard_pty_verified || s.shared.exited.load(Ordering::Acquire) ||
        s.shared.stop.load(Ordering::Acquire) { return 0; }
    s.shell_pid
}

/// Cheap readiness admission only: do not block the GUI on a PTY worker.
/// Zero is unknown, never evidence that an existing preview is current.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_preview_generation(session:*const MytermSession)->u64{
    let Some(s)=(unsafe{session.as_ref()})else{return 0;};
    match s.terminal.try_lock(){
        Ok(backend)=>backend.selection_generation(),
        Err(_)=>0,
    }
}
/// PTY worker has completed its active loop and published the final exit.
/// Unlike clipboard authority, this does not depend on tty verification or
/// a stop request. Retained-history maintenance can still be in progress.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_worker_exited(s: *const MytermSession) -> bool {
    unsafe { s.as_ref() }.is_some_and(|s| s.shared.exited.load(Ordering::Acquire))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_publish_clipboard_pane(s: *const MytermSession) -> c_int {
    clipboard_authority::publish(unsafe { myterm_clipboard_shell(s) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_cwd(s: *mut MytermSession, out: *mut u8, capacity: usize) -> usize {
    use std::os::unix::ffi::OsStrExt;
    let Some(s) = (unsafe { s.as_ref() }) else {
        return 0;
    };
    let Some(fg) = s.foreground_group() else {
        return 0;
    };
    let dir = [fg, s.shell_pid].into_iter().find_map(|pid| {
        let (_, session, _) = process_groups(pid)?;
        if session != s.shell_pid {
            return None;
        }
        std::fs::read_link(format!("/proc/{pid}/cwd"))
            .ok()
            .filter(|p| p.is_dir())
    });
    let Some(dir) = dir else {
        return 0;
    };
    let bytes = dir.as_os_str().as_bytes();
    if !out.is_null() && bytes.len() <= capacity {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len()) };
    }
    bytes.len()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_foreground_codex(s: *mut MytermSession) -> u32 {
    let Some(s) = (unsafe { s.as_ref() }) else {
        return 0;
    };
    let Some(fg) = s.foreground_group() else {
        return 0;
    };
    let matches = |pid: u32| {
        process_groups(pid).is_some_and(|(pgrp, session, _)| pgrp == fg && session == s.shell_pid)
            && std::fs::read_link(format!("/proc/{pid}/exe"))
                .ok()
                .is_some_and(|p| p.file_name().is_some_and(|n| n == "codex"))
    };
    if matches(fg) {
        return fg;
    }
    // Only on explicit Ctrl+V, never during rendering or an idle poll.
    std::fs::read_dir("/proc")
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .find(|&pid| matches(pid))
        .unwrap_or(0)
}
#[repr(C)]
pub struct MytermNotice {
    pub kind: u32,
    pub title_len: u32,
    pub body_len: u32,
    pub title: [u8; 256],
    pub body: [u8; 2048],
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_take_notification(
    s: *mut MytermSession,
    out: *mut MytermNotice,
) -> c_int {
    let (Some(s), Some(out)) = (unsafe { s.as_ref() }, unsafe { out.as_mut() }) else {
        return 0;
    };
    let Some(n) = mutex(&s.shared.notices).pending.pop_front() else {
        return 0;
    };
    out.kind = n.kind;
    out.title_len = n.title.len() as u32;
    out.body_len = n.body.len() as u32;
    out.title[..n.title.len()].copy_from_slice(n.title.as_bytes());
    out.body[..n.body.len()].copy_from_slice(n.body.as_bytes());
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_new(
    cols: u32,
    rows: u32,
    history: u32,
    cwd: *const c_char,
    shell: *const c_char,
) -> *mut MytermSession {
    unsafe { myterm_new_with_primary(cols, rows, history, cwd, shell, 0) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_new_with_primary(
    cols: u32,
    rows: u32,
    history: u32,
    cwd: *const c_char,
    shell: *const c_char,
    primary: u8,
) -> *mut MytermSession {
    let result = (|| {
        let size = Size::new(cols, rows).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "terminal dimensions out of bounds",
            )
        })?;
        let cwd = unsafe { optional_string(cwd)? }.map(PathBuf::from);
        let shell = unsafe { optional_string(shell)? };
        MytermSession::new(size, history, cwd, shell, primary != 0)
    })();
    match result {
        Ok(session) => Box::into_raw(Box::new(session)),
        Err(error) => {
            fail(&error.to_string());
            std::ptr::null_mut()
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn myterm_last_error() -> *const c_char {
    LAST_ERROR.with(|value| value.borrow().as_ptr())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_stop(session: *mut MytermSession) {
    if let Some(s) = unsafe { session.as_ref() } {
        s.request_stop();
    }
}
// Call only after the UI has destroyed all sessions, never from a pane event.
// Bound process shutdown even if a child is stuck in uninterruptible sleep.
#[unsafe(no_mangle)]
pub extern "C" fn myterm_wait_workers(timeout_ms: u32) -> c_int {
    let count = mutex(&LIVE_WORKERS);
    let timeout = Duration::from_millis(u64::from(timeout_ms.min(2000)));
    let (count, _) = WORKERS_CHANGED
        .wait_timeout_while(count, timeout, |n| *n != 0)
        .unwrap_or_else(|e| e.into_inner());
    i32::from(*count == 0)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_free(session: *mut MytermSession) {
    if !session.is_null() {
        drop(unsafe { Box::from_raw(session) });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_fd(session: *mut MytermSession) -> c_int {
    unsafe { session.as_ref() }.map_or(-1, |s| s.shared.ready.fd())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_drain(session: *mut MytermSession) {
    if let Some(s) = unsafe { session.as_ref() } {
        s.shared.drain_ready();
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_set_render_interest(session: *mut MytermSession, interested: bool) {
    if let Some(s) = unsafe { session.as_ref() } {
        s.shared.set_render_interest(interested);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_take_frontend_rejected(session:*mut MytermSession)->i32{
    unsafe{session.as_ref()}.is_some_and(|s|s.shared.frontend_rejected.swap(false,Ordering::AcqRel)) as i32
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_take_frontend_view_scrolled(session:*mut MytermSession)->i32{
    unsafe{session.as_ref()}.is_some_and(|s|s.shared.frontend_view_scrolled.swap(false,Ordering::AcqRel)) as i32
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_input(
    session: *mut MytermSession,
    bytes: *const u8,
    len: usize,
) -> c_int {
    let Some(s) = (unsafe { session.as_ref() }) else {
        return 0;
    };
    if len == 0 {
        return 1;
    }
    if len > INPUT_LIMIT || bytes.is_null() {
        return 0;
    }
    s.shared
        .enqueue(unsafe { std::slice::from_raw_parts(bytes, len) }, 0) as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_resize(session: *mut MytermSession, cols: u32, rows: u32) -> c_int {
    let (Some(s), Some(size)) = (unsafe { session.as_ref() }, Size::new(cols, rows)) else {
        return 0;
    };
    if s.shared.exited.load(Ordering::Acquire) && !s.shared.stop.load(Ordering::Acquire) {
        // The child has been reaped and no PTY can consume a queued resize.
        // Retained history is still a normal viewport; update the existing
        // model directly (the optional final compaction uses the same lock
        // for one bounded page at a time).
        let mut terminal = mutex(&s.terminal);
        if terminal.resize(size).is_err() { return 0; }
        *mutex(&s.shared.size) = size;
        drop(terminal);
        s.shared.ready.signal();
        return 1;
    }
    s.shared.queue_resize(size) as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_scroll(session: *mut MytermSession, lines: i32) {
    if let Some(s) = unsafe { session.as_ref() } {
        let mut terminal=mutex(&s.terminal);
        s.shared.frontend_view_epoch.fetch_add(1,Ordering::Release);
        terminal.scroll(Some(lines.clamp(-2000, 2000)));
        s.shared.command.signal();
        s.shared.ready.signal();
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_scroll_fraction(session:*mut MytermSession,numerator:u32,denominator:u32) {
    if let Some(s)=unsafe{session.as_ref()} {
        let mut terminal=mutex(&s.terminal);
        s.shared.frontend_view_epoch.fetch_add(1,Ordering::Release);
        let applied=terminal.scroll_fraction(numerator,denominator);
        if applied {s.shared.command.signal();s.shared.ready.signal();}
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_scroll_bottom(session: *mut MytermSession) {
    if let Some(s) = unsafe { session.as_ref() } {
        let mut terminal=mutex(&s.terminal);
        s.shared.frontend_view_epoch.fetch_add(1,Ordering::Release);
        terminal.scroll(None);
        s.shared.command.signal();
        s.shared.ready.signal();
    }
}

const BASE: [u32; 16] = [
    0x1d1f21, 0xcc6666, 0xb5bd68, 0xf0c674, 0x81a2be, 0xb294bb, 0x8abeb7, 0xc5c8c6, 0x666666,
    0xd54e53, 0xb9ca4a, 0xe7c547, 0x7aa6da, 0xc397d8, 0x70c0b1, 0xeaeaea,
];
fn dim(rgb: u32) -> u32 {
    (((rgb >> 16) & 255) * 2 / 3) << 16 | (((rgb >> 8) & 255) * 2 / 3) << 8 | ((rgb & 255) * 2 / 3)
}
fn default_color(idx: usize) -> u32 {
    match idx {
        0..=15 => BASE[idx],
        16..=231 => {
            const LEVEL: [u32; 6] = [0, 95, 135, 175, 215, 255];
            let i = idx - 16;
            LEVEL[i / 36] << 16 | LEVEL[(i / 6) % 6] << 8 | LEVEL[i % 6]
        }
        232..=255 => (8 + (idx as u32 - 232) * 10) * 0x010101,
        256 => 0xffffff,
        257 => 0x000000,
        258 => 0xffffff,
        259..=266 => dim(BASE[idx - 259]),
        267 => 0xf2f2f2,
        268 => dim(0xffffff),
        _ => 0xffffff,
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_snapshot(
    session: *mut MytermSession,
    cells: *mut MytermCell,
    capacity: usize,
    meta: *mut MytermSnapshot,
) -> usize {
    let Some(s) = (unsafe { session.as_ref() }) else {
        return 0;
    };
    unsafe { mutex(&s.terminal).snapshot(cells, capacity, meta) }
}
/// Incrementally update a caller-owned viewport and return changed row bits.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_snapshot_update(
    session: *mut MytermSession,
    cells: *mut MytermCell,
    capacity: usize,
    meta: *mut MytermSnapshot,
    previous_cols: u32,
    previous_rows: u32,
    damage: *mut u64,
) -> usize {
    let Some(s) = (unsafe { session.as_ref() }) else {
        return 0;
    };
    let mut b = mutex(&s.terminal);
    let size = b.viewport_size();
    let force = previous_cols != size.cols || previous_rows != size.rows;
    unsafe { b.snapshot_rows(cells, capacity, meta, damage, force) }
}
/// Exact changed columns including old/new shaping runs. `spans` has 256 entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_snapshot_update_spans(
    session: *mut MytermSession,
    cells: *mut MytermCell,
    capacity: usize,
    meta: *mut MytermSnapshot,
    previous_cols: u32,
    previous_rows: u32,
    damage: *mut u64,
    spans: *mut MytermDamageSpan,
) -> usize {
    let Some(s) = (unsafe { session.as_ref() }) else {
        return 0;
    };
    let mut b = mutex(&s.terminal);
    let size = b.viewport_size();
    let force = previous_cols != size.cols || previous_rows != size.rows;
    unsafe { b.snapshot_detail(cells, capacity, meta, damage, spans, force) }
}
/// Versioned detail snapshot: a zero image revision requests the legacy
/// full graphics path; a nonzero token permits exact static-image damage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_snapshot_update_spans_images(
    session:*mut MytermSession,cells:*mut MytermCell,capacity:usize,meta:*mut MytermSnapshot,
    previous_cols:u32,previous_rows:u32,damage:*mut u64,spans:*mut MytermDamageSpan,
    previous_image:u64,image:*mut u64,
)->usize{
    let Some(s)=(unsafe{session.as_ref()}) else{return 0;};
    let mut b=mutex(&s.terminal);
    let size=b.viewport_size();
    let force=previous_cols!=size.cols||previous_rows!=size.rows;
    unsafe{b.snapshot_detail_images(cells,capacity,meta,damage,spans,force,previous_image,image)}
}
/// Exact image extent on consecutive complete snapshots; otherwise a full
/// graphics repaint is required. Older versioned and legacy APIs are kept.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_snapshot_update_image_damage(
    session:*mut MytermSession,cells:*mut MytermCell,capacity:usize,meta:*mut MytermSnapshot,
    previous_cols:u32,previous_rows:u32,damage:*mut u64,spans:*mut MytermDamageSpan,
    previous_image:u64,image:*mut MytermImageDamage
)->usize{
    let Some(s)=(unsafe{session.as_ref()})else{return 0;};
    let mut b=mutex(&s.terminal);
    let size=b.viewport_size();
    let force=previous_cols!=size.cols||previous_rows!=size.rows;
    let mut revision=0u64;
    let needed=unsafe{b.snapshot_detail_images(cells,capacity,meta,damage,spans,force,previous_image,&mut revision)};
    if !image.is_null(){
        let d=if capacity<needed||cells.is_null()||force{MytermImageDamage{revision,previous:previous_image,kind:2,..Default::default()}}
            else{b.image_damage(previous_image,revision)};
        unsafe{image.write(d);}
    }
    needed
}
/// Full preview snapshot with a separate sparse overflow store.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_snapshot_graphemes(
    session:*mut MytermSession,cells:*mut MytermCell,capacity:usize,meta:*mut MytermSnapshot,
    store:*mut *mut MytermGraphemes,
)->usize{
    let Some(s)=(unsafe{session.as_ref()})else{return 0;};
    let mut b=mutex(&s.terminal);
    unsafe{grapheme_view::with_store(store,|store| b.snapshot_detail_graphemes(
        cells,capacity,meta,std::ptr::null_mut(),std::ptr::null_mut(),true,0,std::ptr::null_mut(),store))}
}
/// Overview full snapshot. BUSY leaves buffers and render-cache ownership untouched.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_try_preview_snapshot(
    session:*mut MytermSession,cells:*mut MytermCell,capacity:usize,meta:*mut MytermSnapshot,
    store:*mut *mut MytermGraphemes,revision:*mut u64,
)->usize{
    let Some(s)=(unsafe{session.as_ref()})else{return 0;};
    s.shared.snapshot_waiting.store(true,Ordering::SeqCst);
    let mut b=match s.terminal.try_lock(){
        Ok(b)=>b,Err(TryLockError::WouldBlock)=>return usize::MAX,
        Err(TryLockError::Poisoned(e))=>e.into_inner(),
    };
    s.shared.snapshot_waiting.store(false,Ordering::SeqCst);
    unsafe{grapheme_view::with_store(store,|store| b.snapshot_detail_graphemes(
        cells,capacity,meta,std::ptr::null_mut(),std::ptr::null_mut(),true,0,revision,store))}
}
/// Incremental visible snapshot; store and cell buffer belong to one viewport.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_snapshot_update_graphemes(
    session:*mut MytermSession,cells:*mut MytermCell,capacity:usize,meta:*mut MytermSnapshot,
    previous_cols:u32,previous_rows:u32,damage:*mut u64,spans:*mut MytermDamageSpan,
    previous_image:u64,image:*mut MytermImageDamage,store:*mut *mut MytermGraphemes
)->usize{
    let Some(s)=(unsafe{session.as_ref()})else{return 0;};
    let mut b=mutex(&s.terminal);
    unsafe{ snapshot_update_graphemes_locked(&mut b,cells,capacity,meta,previous_cols,previous_rows,
        damage,spans,previous_image,image,store) }
}

unsafe fn snapshot_update_graphemes_locked(
    b:&mut ghostty::Backend,cells:*mut MytermCell,capacity:usize,meta:*mut MytermSnapshot,
    previous_cols:u32,previous_rows:u32,damage:*mut u64,spans:*mut MytermDamageSpan,
    previous_image:u64,image:*mut MytermImageDamage,store:*mut *mut MytermGraphemes
)->usize{
    let size=b.viewport_size();
    let force=previous_cols!=size.cols||previous_rows!=size.rows;
    let mut revision=0u64;
    let needed=unsafe{grapheme_view::with_store(store,|store| b.snapshot_detail_graphemes(
        cells,capacity,meta,damage,spans,force,previous_image,&mut revision,store))};
    if !image.is_null(){
        let d=if capacity<needed||cells.is_null()||force{MytermImageDamage{revision,previous:previous_image,kind:2,..Default::default()}}
            else{b.image_damage(previous_image,revision)};
        unsafe{image.write(d);}
    }
    needed
}
fn exit_snapshot_capacity(current:Size,target:Size,resize:bool)->usize{
    let current=(current.cols*current.rows) as usize;
    if resize {current.max((target.cols*target.rows) as usize)}else{current}
}
/// Frame-dispatch snapshot only. BUSY and insufficient capacity leave all
/// outputs, dirty spans, selection projection and grapheme ownership alone.
/// A post-reap footer resize is admitted in the SAME terminal-lock scope.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_try_snapshot_update_graphemes(
    session:*mut MytermSession,cells:*mut MytermCell,capacity:usize,meta:*mut MytermSnapshot,
    previous_cols:u32,previous_rows:u32,damage:*mut u64,spans:*mut MytermDamageSpan,
    previous_image:u64,image:*mut MytermImageDamage,store:*mut *mut MytermGraphemes,
    previous_exited:u32,exit_cols:u32,exit_rows:u32,
)->usize{
    let Some(s)=(unsafe{session.as_ref()})else{return 0;};
    let Some(exit_size)=Size::new(exit_cols,exit_rows)else{return 0;};
    // Set before attempting the lock: an unlock between the store and
    // try_lock either supplies readiness or lets this snapshot succeed.
    s.shared.snapshot_waiting.store(true,Ordering::SeqCst);
    let mut b=match s.terminal.try_lock(){
        Ok(b)=>b,
        Err(TryLockError::WouldBlock)=>return usize::MAX,
        Err(TryLockError::Poisoned(e))=>e.into_inner(),
    };
    s.shared.snapshot_waiting.store(false,Ordering::SeqCst);
    let exited=s.shared.exited.load(Ordering::Acquire);
    let old_size=b.viewport_size();
    let resize=exited&&previous_exited==0&&!s.shared.stop.load(Ordering::Acquire)
        &&old_size!=exit_size;
    // Reserve for either truthful result before attempting reflow. If the
    // native resize fails, snapshot the old actual geometry and exit status
    // together (the GUI won't overlay the footer on those cells). Do not
    // make another failed reflow merely to resolve a capacity query.
    let needed=exit_snapshot_capacity(old_size,exit_size,resize);
    if cells.is_null()||capacity<needed{return needed;}
    // Reflow itself is still synchronous once the lock has been acquired;
    // the nonblocking guarantee concerns waiting on the worker's lock.
    let mut force=false;
    if resize&&b.resize(exit_size).is_ok(){
        *mutex(&s.shared.size)=exit_size;
        force=true;
    }
    let result=unsafe{snapshot_update_graphemes_locked(&mut b,cells,capacity,meta,
        if force{0}else{previous_cols},if force{0}else{previous_rows},
        damage,spans,if force{0}else{previous_image},image,store)};
    // publish_exit does not take the terminal lock. If it happened after
    // this admission, retain pre-exit geometry/status for this complete
    // frame; its independent readiness edge admits the next footer frame.
    if !exited {
        if let Some(m)=unsafe{meta.as_mut()}{
            m.exited=0;
            m.exit_code=UNKNOWN_EXIT;
        }
    }
    result
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_set_cell_size(
    session: *mut MytermSession,
    width: u32,
    height: u32,
) -> c_int {
    let Some(s) = (unsafe { session.as_ref() }) else {
        return 0;
    };
    if width == 0 || height == 0 || width > 512 || height > 512
        || s.shared.stop.load(Ordering::Acquire)
    {
        return 0;
    }
    let value = (width << 16) | height;
    let old_pixels = s.shared.pixels.swap(value, Ordering::AcqRel);
    if old_pixels != value {
        let mut q = mutex(&s.shared.commands);
        if s.shared.stop.load(Ordering::Acquire) {
            let _ = s.shared.pixels.compare_exchange(value, old_pixels, Ordering::AcqRel, Ordering::Acquire);
            return 0;
        }
        if q.closed {
            drop(q);
            // The active PTY loop is already retired even if the shell
            // status has not yet been published. Never report success for
            // an update that has no worker left to consume it.
            let mut terminal = mutex(&s.terminal);
            if s.shared.stop.load(Ordering::Acquire) || terminal.refresh_cell_pixels().is_err() {
                let _ = s.shared.pixels.compare_exchange(value, old_pixels, Ordering::AcqRel, Ordering::Acquire);
                return 0;
            }
            drop(terminal);
            s.shared.ready.signal();
        } else {
            let wake = q.resize.is_none() && !q.pixels_changed;
            q.pixels_changed = true;
            drop(q);
            if wake { s.shared.command.signal(); }
        }
    }
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_release_render_cache(session: *mut MytermSession) -> u64 {
    let Some(s) = (unsafe { session.as_ref() }) else { return 0; };
    let token = s.shared.request_render_release();
    if try_render_release(&s.shared, &s.terminal, token) {
        s.shared.command.signal(); // recompute the animation deadline
        0
    } else {
        s.shared.command.signal(); // the existing PTY worker owns deferred work
        token
    }
}
fn try_render_release(shared: &Shared, terminal: &Mutex<ghostty::Backend>, token: u64) -> bool {
    if token == 0 || shared.pending_render_release() != token { return true; }
    match terminal.try_lock() {
        Ok(mut term) => {
            if shared.consume_render_release(token) { term.release_render(); }
            true
        }
        Err(TryLockError::WouldBlock) => false,
        Err(TryLockError::Poisoned(_)) => {
            shared.consume_render_release(token);
            true
        }
    }
}
/// Retry an exact retired-worker release; stale tokens cannot touch a newer
/// visual snapshot or request. True means this token is no longer pending.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_retry_render_cache_release(session: *mut MytermSession, token: u64) -> bool {
    let Some(s) = (unsafe { session.as_ref() }) else { return true; };
    if token == 0 || s.shared.pending_render_release() != token { return true; }
    if !s.shared.exited.load(Ordering::Acquire) { return false; }
    try_render_release(&s.shared, &s.terminal, token)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_visit_images(
    session: *mut MytermSession,
    layer: u32,
    callback: Option<unsafe extern "C" fn(*mut c_void, *const MytermImage)>,
    userdata: *mut c_void,
) -> usize {
    let (Some(s), Some(cb)) = (unsafe { session.as_ref() }, callback) else {
        return 0;
    };
    mutex(&s.terminal).visit_images(layer, cb, userdata)
}
/// 1: matching complete placement snapshot; 0: stale/error, recover full paint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_visit_images_at(
    session:*mut MytermSession,layer:u32,revision:u64,
    callback:Option<unsafe extern "C" fn(*mut c_void,*const MytermImage)>,userdata:*mut c_void
)->c_int{
    let (Some(s),Some(cb))=(unsafe{session.as_ref()},callback) else{return 0;};
    mutex(&s.terminal).visit_images_at(layer,revision,cb,userdata) as c_int
}
/// Preview layer: -1 busy (normal unlock wake), 0 stale, 1 complete.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_try_preview_images_at(
    session:*mut MytermSession,layer:u32,revision:u64,
    callback:Option<unsafe extern "C" fn(*mut c_void,*const MytermImage)>,userdata:*mut c_void,
)->c_int{
    let (Some(s),Some(cb))=(unsafe{session.as_ref()},callback)else{return 0;};
    if revision==0{return 0;}
    s.shared.snapshot_waiting.store(true,Ordering::SeqCst);
    let mut b=match s.terminal.try_lock(){
        Ok(b)=>b,Err(TryLockError::WouldBlock)=>return -1,
        Err(TryLockError::Poisoned(e))=>e.into_inner(),
    };
    s.shared.snapshot_waiting.store(false,Ordering::SeqCst);
    b.visit_images_at(layer,revision,cb,userdata) as c_int
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_memory(
    session: *mut MytermSession,
    meta: *mut MytermMemory,
) -> c_int {
    let Some(s) = (unsafe { session.as_ref() }) else {
        return 0;
    };
    if meta.is_null() {
        return 0;
    }
    if let Some(v) = mutex(&s.terminal).memory() {
        unsafe { meta.write(v) };
        1
    } else {
        0
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_word_range(
    session: *mut MytermSession,
    index: u32,
    first: *mut u32,
    last: *mut u32,
) -> c_int {
    let (Some(s), Some(first), Some(last)) = (
        unsafe { session.as_ref() },
        unsafe { first.as_mut() },
        unsafe { last.as_mut() },
    ) else {
        return 0;
    };
    let Some((a, b)) = mutex(&s.terminal).word_range(index) else {
        return 0;
    };
    *first = a;
    *last = b;
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_key(
    session: *mut MytermSession,
    action: u32,
    key: u32,
    mods: u16,
    consumed: u16,
    unshifted: u32,
    text: *const u8,
    len: usize,
) -> c_int {
    let Some(s) = (unsafe { session.as_ref() }) else {
        return -1;
    };
    if len > 1024 || (len > 0 && text.is_null()) {
        return -1;
    }
    let text = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(text, len) }
    };
    mutex(&s.terminal).key_input(action, key, mods, consumed, unshifted, text)
}

/// Mouse interaction is encoded from the live VT state, not UI mode guesses.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_mouse(
    session: *mut MytermSession,
    action: u32,
    button: u32,
    mods: u16,
    pressed: bool,
    x: f32,
    y: f32,
    cell_width: u32,
    cell_height: u32,
) -> c_int {
    let Some(s) = (unsafe { session.as_ref() }) else {
        return -1;
    };
    mutex(&s.terminal).mouse_input(action, button, mods, pressed, x, y, cell_width, cell_height)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_kitty_keyboard_flags(session: *mut MytermSession) -> u32 {
    let Some(s) = (unsafe { session.as_ref() }) else {
        return 0;
    };
    mutex(&s.terminal).kitty_keyboard()
}

mod ui_model;
mod history_selection;
mod pane_ui;
mod native_key;

#[cfg(test)]
mod command_queue_tests {
    use super::*;

    #[test]
    fn idle_paste_transfers_storage_but_preserves_queued_input_and_key_reservations() {
        let shared = Shared::new(Size::new(8,4).unwrap()).unwrap();
        let paste = vec![b'p'; INPUT_LIMIT];
        let allocation = paste.as_ptr();
        assert!(shared.enqueue_paste(paste));
        {
            let mut q = mutex(&shared.commands);
            assert_eq!(q.input.as_slices().0.as_ptr(), allocation);
            assert_eq!(q.input_epoch, 1);
            q.write_input(&mut std::io::sink(), true).unwrap();
            assert_eq!(q.input.capacity(), 0);
        }
        assert_eq!(shared.command.drain(), 1);
        assert!(shared.enqueue_reported_key(b"k"));
        assert!(!shared.enqueue_paste(vec![b'p'; INPUT_LIMIT]));
        assert!(shared.enqueue_paste(vec![b'p'; INPUT_LIMIT - 1]));
        assert!(shared.enqueue_held_key_release(b"r"));
        let mut q = mutex(&shared.commands);
        assert_eq!(q.input_epoch, 4);
        assert_eq!(q.input.pop_front(), Some(b'k'));
        assert_eq!(q.input.pop_back(), Some(b'r'));
        assert_eq!(q.input.len(), INPUT_LIMIT - 1);
        assert!(q.input.iter().all(|&b| b == b'p'));
        q.write_input(&mut std::io::sink(), true).unwrap();
        drop(q);
        assert_eq!(shared.command.drain(), 1);

        // The press may have reached the child before a paste arrives.
        // An empty FIFO can still have an outstanding release reservation.
        assert!(shared.enqueue_reported_key(b"k"));
        mutex(&shared.commands).write_input(&mut std::io::sink(), true).unwrap();
        assert!(shared.enqueue_paste(vec![b'x'; INPUT_LIMIT]));
        assert!(shared.enqueue_held_key_release(b"r"));
        let q = mutex(&shared.commands);
        assert_eq!(q.input.len(), INPUT_LIMIT + 1);
        assert_eq!(q.input.back(), Some(&b'r'));
        assert_eq!(q.key_release_reserved, 0);
    }

    #[test]
    fn input_queue_edge_only_counts_real_eventfd_and_preserves_fifo() {
        fn count(w: &Wake) -> u64 {
            let mut value=0u64;
            let n=unsafe{libc::read(w.fd(),(&mut value as *mut u64).cast(),8)};
            if n==8 {value} else {
                assert_eq!(n,-1);
                assert_eq!(io::Error::last_os_error().kind(),io::ErrorKind::WouldBlock);
                0
            }
        }
        let expected=std::env::var("MYTERM_INPUT_EDGE_EXPECT").ok()
            .map(|v|v.parse::<u64>().unwrap()).unwrap_or(1);
        assert!(expected==1||expected==512);
        let shared=Shared::new(Size::new(8,4).unwrap()).unwrap();
        for _ in 0..128 {
            assert!(shared.enqueue(b"x",0));
            assert!(shared.enqueue_reported_key(b"P"));
            assert!(shared.enqueue_held_key_release(b"R"));
            assert!(shared.enqueue(b"y",0));
        }
        let wakes=count(&shared.command);
        assert_eq!(wakes,expected);
        {
            let mut q=mutex(&shared.commands);
            assert_eq!(q.input.iter().copied().collect::<Vec<_>>(),b"xPRy".repeat(128));
            assert_eq!(q.input_epoch,512);
            assert_eq!(q.key_release_reserved,0);
            q.input.drain(..256);
        }
        // A partial drain leaves the worker subscribed to POLLOUT on its
        // next pass. The later byte must be admitted, not lose its epoch.
        assert!(shared.enqueue(b"z",0));
        assert_eq!(count(&shared.command),u64::from(expected==512));
        {
            let mut q=mutex(&shared.commands);
            let mut want=b"xPRy".repeat(64);want.push(b'z');
            assert_eq!(q.input.iter().copied().collect::<Vec<_>>(),want);
            assert_eq!(q.input_epoch,513);q.input.clear();
        }
        // A completely drained queue must always get a new edge.
        assert!(shared.enqueue(b"n",0));assert_eq!(count(&shared.command),1);
        // Independent resize wake is not suppressed by the nonempty input.
        assert!(shared.queue_resize(Size::new(9,4).unwrap()));assert_eq!(count(&shared.command),1);
        // Model the worker's exact write/interest branch against a real
        // saturated kernel stream. A failed write owns no bytes; the
        // pending FIFO remains subscribed to POLLOUT without another edge.
        let (mut writer,mut reader)=std::os::unix::net::UnixStream::pair().unwrap();
        writer.set_nonblocking(true).unwrap();reader.set_nonblocking(true).unwrap();
        let filler=[0u8;4096];let mut filled=0;
        loop {
            match writer.write(&filler) {
                Ok(n)=>{assert!(n>0);filled+=n;assert!(filled<16*1024*1024);}
                Err(e) if e.kind()==io::ErrorKind::WouldBlock=>break,
                Err(e)=>panic!("owned stream fill: {e}"),
            }
        }
        let mut pollfd=libc::pollfd{fd:writer.as_raw_fd(),events:libc::POLLOUT,revents:0};
        assert_eq!(unsafe{libc::poll(&mut pollfd,1,0)},0);
        {
            let mut q=mutex(&shared.commands);
            assert!(q.resize.take().is_some());
            assert_eq!(writer.write(b"n").unwrap_err().kind(),io::ErrorKind::WouldBlock);
            q.write_input(&mut writer,false).unwrap();
            assert_eq!(q.input.iter().copied().collect::<Vec<_>>(),b"n");
        }
        assert!(shared.enqueue(b"m",0));
        assert_eq!(count(&shared.command),u64::from(expected==512));
        let mut buffer=[0u8;4096];let mut drained=0;
        while drained<filled {
            let n=reader.read(&mut buffer).unwrap();assert!(n>0);
            assert!(buffer[..n].iter().all(|b|*b==0));drained+=n;
        }
        assert_eq!(drained,filled);
        assert_eq!(unsafe{libc::poll(&mut pollfd,1,1000)},1);
        assert_ne!(pollfd.revents&libc::POLLOUT,0);
        {
            let mut q=mutex(&shared.commands);
            q.write_input(&mut writer,true).unwrap();
            assert!(q.input.is_empty());
        }
        let mut delivered=[0u8;2];reader.read_exact(&mut delivered).unwrap();
        assert_eq!(&delivered,b"nm");
        assert!(shared.enqueue(b"stop-pending",0));assert_eq!(count(&shared.command),1);
        let shared=Arc::new(shared);let size=Size::new(8,4).unwrap();
        let session=MytermSession{terminal:Arc::new(Mutex::new(ghostty::Backend::new(size,10,shared.clone()).unwrap())),
            shared:shared.clone(),worker:None,shell_pid:123,clipboard_pty_verified:false,close_identity:None};
        shared.command.drain();
        session.request_stop();assert_eq!(count(&shared.command),1);
        assert!(!shared.enqueue(b"late",0));assert_eq!(count(&shared.command),0);
        let other=Shared::new(Size::new(8,4).unwrap()).unwrap();
        assert!(other.enqueue_reported_key(b"P"));assert_eq!(count(&other.command),1);
        {
            let mut q=mutex(&other.commands);q.input.clear();
            assert_eq!(q.key_release_reserved,KEY_RELEASE_BYTES);
        }
        // A held release may be the first byte after its press drained.
        assert!(other.enqueue_held_key_release(b"R"));assert_eq!(count(&other.command),1);
        {
            let q=mutex(&other.commands);
            assert_eq!(q.input.iter().copied().collect::<Vec<_>>(),b"R");
            assert_eq!(q.input_epoch,2);assert_eq!(q.key_release_reserved,0);
        }
        assert!(!other.enqueue_held_key_release(b"orphan"));
        assert!(other.enqueue(b"",0));assert_eq!(count(&other.command),0);
        println!("ACTUAL_MYTERM_INPUT_BURST_WAKE_COUNT admissions=512 command={wakes}");
        println!("ACTUAL_MYTERM_INPUT_PARTIAL_DRAIN_EAGAIN_POLLOUT_FIFO_EPOCH_RESERVED_RELEASE_RESIZE_STOP_FRESH_EDGE_PASS");
    }

    #[test]
    fn input_queue_real_pty_paused_reader_burst_then_idle_tail() {
        use std::os::unix::fs::PermissionsExt;
        struct Scratch(PathBuf);
        impl Drop for Scratch {fn drop(&mut self){let _=std::fs::remove_dir_all(&self.0);}}
        let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root=std::env::temp_dir().join(format!("myterm-input-edge-{}-{stamp}",std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let root=Scratch(root);let script=root.0.join("owned-reader");
        std::fs::write(&script,r#"#!/usr/bin/python3
import os,pathlib,time,tty
p=pathlib.Path(".")
tty.setraw(0)
(p/"ready").write_text(str(os.getpid()))
end=time.monotonic()+8
while not (p/"release").exists():
    assert time.monotonic()<end
    time.sleep(.005)
out=bytearray()
while len(out)<61440:
    b=os.read(0,61440-len(out))
    assert b
    out.extend(b)
(p/"bulk").write_bytes(out)
(p/"bulk-ready").touch()
tail=os.read(0,1)
assert tail==b"\xa5"
(p/"tail").write_bytes(tail)
"#).unwrap();
        std::fs::set_permissions(&script,std::fs::Permissions::from_mode(0o700)).unwrap();
        let s=MytermSession::new(Size::new(80,24).unwrap(),100,Some(root.0.clone()),Some(script.to_string_lossy().into_owned()),false).unwrap();
        let wait=|label:&str,ok:&dyn Fn()->bool| {
            let deadline=Instant::now()+Duration::from_secs(5);
            while !ok(){assert!(Instant::now()<deadline,"timeout {label}");thread::sleep(Duration::from_millis(2));}
        };
        wait("owned raw PTY ready",&||std::fs::read_to_string(root.0.join("ready")).ok().as_deref()==Some(s.shell_pid.to_string().as_str()));
        assert_eq!(std::fs::read_to_string(root.0.join("ready")).unwrap(),s.shell_pid.to_string());
        let mut expected=Vec::with_capacity(61440);
        for i in 0..512u32 {
            let chunk:Vec<u8>=(0..120u32).map(|j|((i*120+j)%251) as u8).collect();
            expected.extend_from_slice(&chunk);
            assert!(s.shared.enqueue(&chunk,0));
        }
        let backlog=mutex(&s.shared.commands).input.len();
        assert!(backlog>0,"paused synthetic PTY did not establish real backlog");
        std::fs::write(root.0.join("release"),b"").unwrap();
        wait("owned bulk read after backpressure",&||root.0.join("bulk-ready").is_file());
        assert_eq!(std::fs::read(root.0.join("bulk")).unwrap(),expected);
        wait("exact queue drained",&||mutex(&s.shared.commands).input.is_empty());
        // No PTY output in this fixture. Allow the actual worker to return
        // to its ordinary idle poll before a new empty→nonempty admission.
        thread::sleep(Duration::from_millis(120));
        assert!(s.shared.enqueue(b"\xa5",0));
        wait("owned tail after idle",&||root.0.join("tail").is_file()&&s.shared.exited.load(Ordering::Acquire));
        assert_eq!(std::fs::read(root.0.join("tail")).unwrap(),b"\xa5");
        assert_eq!(s.shared.exit_code.load(Ordering::Acquire),0);
        println!("ACTUAL_MYTERM_PTY_PAUSED_READER_BACKLOG={backlog} exact_bulk_bytes=61440 idle_tail_bytes=1");
    }

    #[test]
    fn held_key_release_reservation_is_bounded_fifo_and_preallocated() {
        let shared=Shared::new(Size::new(8,4).unwrap()).unwrap();
        let owners=KEY_RELEASE_LIMIT/KEY_RELEASE_BYTES;
        assert_eq!(mutex(&shared.commands).input.capacity(),0);
        assert!(!shared.enqueue_held_key_release(b"orphan"));
        for _ in 0..owners { assert!(shared.enqueue_reported_key(b"p")); }
        assert!(!shared.enqueue_reported_key(b"excess"));
        assert!(shared.enqueue(&vec![b'x';INPUT_LIMIT-owners],0));
        assert!(shared.enqueue(&vec![b'r';RESPONSE_LIMIT],RESPONSE_LIMIT));
        assert!(!shared.enqueue(b"x",0));
        assert!(!shared.enqueue(b"r",RESPONSE_LIMIT));
        let capacity=mutex(&shared.commands).input.capacity();
        assert_eq!(mutex(&shared.commands).key_release_reserved,KEY_RELEASE_LIMIT);
        assert!(capacity<=INPUT_LIMIT+RESPONSE_LIMIT+KEY_RELEASE_LIMIT);
        assert!(!shared.enqueue_held_key_release(&[b'o';KEY_RELEASE_BYTES+1]));
        for i in 0..owners {
            assert!(shared.enqueue_held_key_release(&[b'k';KEY_RELEASE_BYTES]));
            let q=mutex(&shared.commands);
            assert_eq!(q.input.capacity(),capacity,"release allocated after press");
            assert_eq!(q.key_release_reserved,KEY_RELEASE_LIMIT-(i+1)*KEY_RELEASE_BYTES);
        }
        assert!(!shared.enqueue_held_key_release(b"orphan"));
        let q=mutex(&shared.commands);
        assert_eq!(q.input.len(),INPUT_LIMIT+RESPONSE_LIMIT+KEY_RELEASE_LIMIT);
        assert!(q.input.iter().take(owners).all(|b|*b==b'p'));
        assert!(q.input.iter().skip(owners).take(INPUT_LIMIT-owners).all(|b|*b==b'x'));
        assert!(q.input.iter().skip(INPUT_LIMIT).take(RESPONSE_LIMIT).all(|b|*b==b'r'));
        assert!(q.input.iter().skip(INPUT_LIMIT+RESPONSE_LIMIT).all(|b|*b==b'k'));
        drop(q);
        // A mode change may encode no release. It still retires its slot,
        // doesn't wake the PTY, and can free a drained high-water queue.
        let shared=Shared::new(Size::new(8,4).unwrap()).unwrap();
        assert!(shared.enqueue_reported_key(b"p"));
        assert!(shared.enqueue(&vec![b'x';INPUT_LIMIT-1],0));
        shared.command.drain();
        let epoch={let mut q=mutex(&shared.commands);q.input.clear();q.input_epoch};
        assert!(shared.enqueue_held_key_release(b""));
        let q=mutex(&shared.commands);
        assert_eq!((q.key_release_reserved,q.input.capacity(),q.input_epoch),(0,0,epoch));
        drop(q);
        let mut fd=libc::pollfd{fd:shared.command.fd(),events:libc::POLLIN,revents:0};
        assert_eq!(unsafe{libc::poll(&mut fd,1,0)},0);
        shared.close_commands();
        assert!(shared.enqueue_held_key_release(b"retired"));
    }

    #[test]
    fn exit_snapshot_capacity_covers_failed_and_successful_reflow() {
        let current=Size::new(8,4).unwrap();
        let shrink=Size::new(8,3).unwrap();
        let grow=Size::new(12,5).unwrap();
        // No actual OOM: prove that both possible complete output geometries
        // fit before a resize attempt, including a failed shrinking reflow.
        assert_eq!(exit_snapshot_capacity(current,shrink,true),32);
        assert_eq!(exit_snapshot_capacity(current,grow,true),60);
        assert_eq!(exit_snapshot_capacity(current,grow,false),32);
    }

    #[test]
    fn preview_generation_distinguishes_catchup_readiness_and_actual_output(){
        let size=Size::new(8,4).unwrap();
        let shared=Arc::new(Shared::new(size).unwrap());
        let session=MytermSession{
            terminal:Arc::new(Mutex::new(ghostty::Backend::new(size,100,shared.clone()).unwrap())),
            shared:shared.clone(),worker:None,shell_pid:123,
            clipboard_pty_verified:false,close_identity:None,
        };
        let ptr=&session as *const MytermSession;
        let generation=||unsafe{myterm_preview_generation(ptr)};
        let ready=||{
            let mut fd=libc::pollfd{fd:shared.ready.fd(),events:libc::POLLIN,revents:0};
            assert!(unsafe{libc::poll(&mut fd,1,0)}>=0);
            fd.revents&libc::POLLIN!=0
        };
        let first=generation();assert_ne!(first,0);
        assert_eq!(unsafe{myterm_preview_generation(std::ptr::null())},0);
        shared.drain_ready();
        shared.set_render_interest(false);
        shared.set_render_interest(true);
        assert!(ready());shared.drain_ready();
        // A catch-up edge after an already-current paint is not content.
        assert_eq!(generation(),first);
        // Real worker lock contention must fail open immediately.
        let held=mutex(&session.terminal);
        assert_eq!(generation(),0);
        drop(held);
        assert_eq!(generation(),first);
        // Drain/check before a later write; its own readiness cannot be lost.
        shared.drain_ready();
        assert_eq!(generation(),first);
        assert!(mutex(&session.terminal).write(b"new text"));
        shared.signal_render();assert!(ready());
        let changed=generation();assert_ne!(changed,first);
        let mut cells=vec![MytermCell::default();32];
        let mut meta=MytermSnapshot::default();
        assert_eq!(unsafe{mutex(&session.terminal).snapshot(cells.as_mut_ptr(),cells.len(),&mut meta)},cells.len());
        assert_eq!(meta.generation,changed);
        assert_eq!(generation(),changed);
        mutex(&session.terminal).resize(Size::new(9,4).unwrap()).unwrap();
        let resized=generation();assert_ne!(resized,changed);
        // The exit edge is separately tracked, not a fake terminal generation.
        shared.drain_ready();publish_exit(&shared,None);assert!(ready());
        assert_eq!(generation(),resized);
        assert!(unsafe{myterm_worker_exited(ptr)});
    }

    #[test]
    fn overview_snapshot_and_image_busy_coalesce_without_touching_outputs() {
        let size=Size::new(8,4).unwrap();
        let shared=Arc::new(Shared::new(size).unwrap());
        let session=MytermSession{
            terminal:Arc::new(Mutex::new(ghostty::Backend::new(size,100,shared.clone()).unwrap())),
            shared:shared.clone(),worker:None,shell_pid:123,clipboard_pty_verified:false,close_identity:None,
        };
        let ptr=(&session as *const MytermSession).cast_mut();
        let mut cells=vec![MytermCell::default();32];
        let mut meta=MytermSnapshot::default();let mut store=std::ptr::null_mut();
        let mut revision=0;
        // Genuine one-pixel green Kitty placement, below text. A full
        // preview requests a revision without consuming visible spans.
        assert!(mutex(&session.terminal).write(b"old\x1b[2;1H\x1b_Ga=T,t=d,f=32,s=1,v=1,i=72,c=1,r=1,C=1,z=-1,q=2;AP8A/w==\x1b\\"));
        let mut visible=vec![MytermCell::default();32];
        let mut visible_meta=MytermSnapshot::default();let mut visible_store=std::ptr::null_mut();
        let mut damage=[0u64;4];let mut spans=[MytermDamageSpan::default();256];
        let mut graphics=MytermImageDamage::default();
        assert_eq!(unsafe{myterm_try_snapshot_update_graphemes(ptr,visible.as_mut_ptr(),visible.len(),&mut visible_meta,
            0,0,damage.as_mut_ptr(),spans.as_mut_ptr(),0,&mut graphics,&mut visible_store,0,8,3)},32);
        assert_eq!(visible_meta.has_images,1);assert_ne!(graphics.revision,0);
        #[derive(Default)]struct Observed{count:usize,pixels:Vec<u8>}
        unsafe extern "C" fn capture(p:*mut c_void,image:*const MytermImage){
            let o=unsafe{&mut *p.cast::<Observed>()};let image=unsafe{&*image};
            o.count+=1;
            if image.len<=16&&!image.pixels.is_null(){o.pixels.extend_from_slice(unsafe{std::slice::from_raw_parts(image.pixels,image.len)});}
        }
        let verify_image=|revision:u64| {
            assert_ne!(revision,0);
            for layer in 0..3{
                let mut o=Observed::default();
                assert_eq!(unsafe{myterm_try_preview_images_at(ptr,layer,revision,Some(capture),(&mut o as *mut Observed).cast())},1);
                if layer==1{assert_eq!(o.count,1);assert_eq!(o.pixels,[0,255,0,255]);}
                else{assert_eq!(o.count,0);assert!(o.pixels.is_empty());}
            }
        };
        assert_eq!(unsafe{myterm_try_preview_snapshot(ptr,cells.as_mut_ptr(),cells.len(),&mut meta,&mut store,&mut revision)},32);
        assert_eq!(meta.has_images,1);assert_eq!(revision,graphics.revision);verify_image(revision);
        let old=cells.clone();let old_generation=meta.generation;let old_revision=revision;let old_store=store;
        shared.set_render_interest(true);shared.drain_ready();
        let wake=SnapshotUnlockWake(&shared);let mut held=mutex(&session.terminal);held.write(b"\x1b[HNEW");shared.drain_ready();
        unsafe extern "C" fn never(_: *mut c_void,_:*const MytermImage){unreachable!();}
        assert_eq!(unsafe{myterm_try_preview_snapshot(ptr,cells.as_mut_ptr(),cells.len(),&mut meta,&mut store,&mut revision)},usize::MAX);
        assert_eq!(unsafe{myterm_try_preview_images_at(ptr,0,7,Some(never),std::ptr::null_mut())},-1);
        assert_eq!(cells,old);assert_eq!(meta.generation,old_generation);assert_eq!(revision,old_revision);assert_eq!(store,old_store);
        assert!(shared.snapshot_waiting.load(Ordering::Acquire));
        drop(held);drop(wake);assert_eq!(shared.drain_ready(),1);
        drop(SnapshotUnlockWake(&shared));assert_eq!(shared.drain_ready(),0);
        assert_eq!(unsafe{myterm_try_preview_snapshot(ptr,cells.as_mut_ptr(),cells.len(),&mut meta,&mut store,&mut revision)},32);
        assert_eq!(cells[0].ch,'N' as u32);assert_ne!(meta.generation,old_generation);
        assert_eq!(revision,old_revision);verify_image(revision);
        // The normal visible owner still sees precisely its own changed
        // text row after a successful full preview and all image borrows.
        let previous_image=graphics.revision;
        assert_eq!(unsafe{myterm_try_snapshot_update_graphemes(ptr,visible.as_mut_ptr(),visible.len(),&mut visible_meta,
            8,4,damage.as_mut_ptr(),spans.as_mut_ptr(),previous_image,&mut graphics,&mut visible_store,0,8,3)},32);
        assert_eq!(visible[0].ch,'N' as u32);assert_eq!(spans[0].first,0);assert!(spans[0].last>=3);
        assert_eq!(graphics.revision,old_revision);assert_eq!(graphics.kind,0);
        unsafe{grapheme_view::myterm_graphemes_free(store);grapheme_view::myterm_graphemes_free(visible_store);};
    }

    #[test]
    fn visible_snapshot_busy_preserves_outputs_and_unlock_readmits_exact_frame() {
        let size=Size::new(8,4).unwrap();
        let shared=Arc::new(Shared::new(size).unwrap());
        let session=MytermSession {
            terminal:Arc::new(Mutex::new(ghostty::Backend::new(size,100,shared.clone()).unwrap())),
            shared:shared.clone(), worker:None, shell_pid:123,
            clipboard_pty_verified:false, close_identity:None,
        };
        let ptr=(&session as *const MytermSession).cast_mut();
        let mut cells=vec![MytermCell::default();32];
        let mut meta=MytermSnapshot::default();
        let mut damage=[0u64;4];
        let mut spans=[MytermDamageSpan::default();256];
        let mut graphics=MytermImageDamage::default();
        let mut store=std::ptr::null_mut();
        let snap=|cells:&mut Vec<MytermCell>,meta:&mut MytermSnapshot,
                  damage:&mut [u64;4],spans:&mut [MytermDamageSpan;256],
                  graphics:&mut MytermImageDamage,store:&mut *mut MytermGraphemes,
                  prev:(u32,u32,u32),exit:(u32,u32)| unsafe{
            myterm_try_snapshot_update_graphemes(ptr,cells.as_mut_ptr(),cells.len(),meta,
                prev.0,prev.1,damage.as_mut_ptr(),spans.as_mut_ptr(),graphics.revision,
                graphics,store,prev.2,exit.0,exit.1)
        };
        // Real native grapheme store, not a sentinel invalid pointer.
        mutex(&session.terminal).write("a\u{301}\u{327}\u{308}|".as_bytes());
        assert_eq!(snap(&mut cells,&mut meta,&mut damage,&mut spans,&mut graphics,
            &mut store,(0,0,0),(8,3)),32);
        let old=cells.clone();
        let old_meta=(meta.cols,meta.rows,meta.generation,meta.cursor_col,meta.exited);
        let old_store=store;
        let mut old_len=0;
        let old_suffix=unsafe{grapheme_view::myterm_graphemes_suffix(store,0,&mut old_len)};
        assert!(old_len>0&&!old_suffix.is_null());
        let old_suffix=unsafe{std::slice::from_raw_parts(old_suffix,old_len)}.to_vec();
        let old_damage=damage;let old_spans=spans;let old_graphics=graphics;
        // Hold the real backend mutex on this thread: a blocking regression
        // cannot pass the bounded harness. Simulate the worker's unlock edge.
        let wake=SnapshotUnlockWake(&shared);
        let mut held=mutex(&session.terminal);
        held.write(b"\x1b[HNEW");
        shared.drain_ready();
        // Frame dispatch and an independently admitted paint may each
        // attempt this same dirty viewport before the background unlock.
        // Both defer, with one readiness receipt and no output mutation.
        for _ in 0..2 {
            assert_eq!(snap(&mut cells,&mut meta,&mut damage,&mut spans,&mut graphics,
                &mut store,(8,4,0),(8,3)),usize::MAX);
        }
        assert_eq!(cells,old);
        assert_eq!((meta.cols,meta.rows,meta.generation,meta.cursor_col,meta.exited),old_meta);
        assert_eq!(store,old_store);assert_eq!(damage,old_damage);
        assert_eq!(spans,old_spans);assert_eq!(graphics,old_graphics);
        let mut n=0;
        let suffix=unsafe{grapheme_view::myterm_graphemes_suffix(store,0,&mut n)};
        assert_eq!(n,old_len);
        assert!(!suffix.is_null());
        assert_eq!(unsafe{std::slice::from_raw_parts(suffix,n)},old_suffix);
        let ready=||{
            let mut fd=libc::pollfd{fd:shared.ready.fd(),events:libc::POLLIN,revents:0};
            assert!(unsafe{libc::poll(&mut fd,1,0)}>=0);
            fd.revents&libc::POLLIN!=0
        };
        assert!(!ready());drop(held);drop(wake);assert!(ready());
        let receipts=shared.drain_ready();
        assert_eq!(receipts,1,"contended frame and paint coalesce");
        drop(SnapshotUnlockWake(&shared));assert!(!ready());
        assert_eq!(snap(&mut cells,&mut meta,&mut damage,&mut spans,&mut graphics,
            &mut store,(8,4,0),(8,3)),32);
        assert_eq!(cells[0].ch,'N' as u32);
        assert_ne!(meta.generation,old_meta.2);
        assert!(!shared.snapshot_waiting.load(Ordering::Acquire));

        // A capacity-only first call must not resize or consume the old
        // viewport. Exit geometry and actual cells are committed together.
        shared.exit_code.store(7,Ordering::Release);
        shared.exited.store(true,Ordering::Release);
        let old_meta=(meta.cols,meta.rows,meta.exited);
        let mut tiny=vec![MytermCell::default();1];
        assert_eq!(snap(&mut tiny,&mut meta,&mut damage,&mut spans,&mut graphics,
            &mut store,(8,4,0),(8,3)),32);
        assert_eq!((meta.cols,meta.rows,meta.exited),old_meta);
        assert_eq!(mutex(&session.terminal).viewport_size().rows,4);
        assert_eq!(snap(&mut cells,&mut meta,&mut damage,&mut spans,&mut graphics,
            &mut store,(8,4,0),(8,3)),24);
        assert_eq!((meta.cols,meta.rows,meta.exited,meta.exit_code),(8,3,1,7));
        assert_eq!(mutex(&shared.size).rows,3);
        unsafe{grapheme_view::myterm_graphemes_free(store)};
    }

    #[test]
    fn render_release_exit_fallback_is_independent_of_clipboard_authority() {
        let size=Size::new(8,4).unwrap();
        let shared=Arc::new(Shared::new(size).unwrap());
        let session=MytermSession {
            terminal:Arc::new(Mutex::new(ghostty::Backend::new(size,100,shared.clone()).unwrap())),
            shared:shared.clone(), worker:None, shell_pid:123,
            clipboard_pty_verified:false, close_identity:None,
        };
        let ptr=(&session as *const MytermSession).cast_mut();
        unsafe {
            assert_eq!(myterm_clipboard_shell(ptr),0);
            assert!(!myterm_worker_exited(ptr));
            let held=mutex(&session.terminal);
            let token=myterm_release_render_cache(ptr);
            assert_ne!(token,0);
            assert!(!myterm_retry_render_cache_release(ptr,token));
            shared.stop.store(true,Ordering::Release);
            assert!(!myterm_worker_exited(ptr));
            shared.stop.store(false,Ordering::Release);
            drop(held);
            // A live, unverified session's release remains the PTY worker's
            // responsibility even when the model lock is not contended.
            assert!(!myterm_retry_render_cache_release(ptr,token));
            assert_eq!(shared.pending_render_release(),token);
            publish_exit(&shared,None);
            assert!(myterm_worker_exited(ptr));
            shared.set_render_interest(true);
            assert!(myterm_retry_render_cache_release(ptr,token));
            let held=mutex(&session.terminal);
            let fresh=myterm_release_render_cache(ptr);
            assert_ne!(fresh,0);
            assert!(!myterm_retry_render_cache_release(ptr,fresh));
            drop(held);
            assert!(myterm_retry_render_cache_release(ptr,fresh));
            assert_eq!(shared.pending_render_release(),0);
        }
    }

    #[test]
    fn close_risk_protects_pending_or_contended_input_before_and_after_snapshot(){
        let shared=Shared::new(Size::new(80,24).unwrap()).unwrap();
        assert_eq!(shared.close_risk_with(||close_guard::SAFE),close_guard::SAFE);
        assert!(shared.enqueue(b"synthetic",0));
        assert_eq!(shared.close_risk_with(||panic!("pending input must fail closed before /proc")),close_guard::UNKNOWN);
        mutex(&shared.commands).input.clear();
        {
            let _held=mutex(&shared.commands);
            assert_eq!(shared.close_risk_with(||panic!("contended queue must not block")),close_guard::UNKNOWN);
        }
        assert_eq!(shared.close_risk_with(||{
            assert!(shared.enqueue(b"race",0));
            close_guard::SAFE
        }),close_guard::UNKNOWN);
        assert!(!mutex(&shared.commands).input.is_empty());
        shared.exited.store(true,Ordering::Release);
        let _held=mutex(&shared.commands);
        assert_eq!(shared.close_risk_with(||panic!("exited pane should close immediately")),close_guard::SAFE);
    }

    #[test]
    fn close_risk_rejects_input_admitted_and_drained_during_snapshot(){
        let shared=Shared::new(Size::new(80,24).unwrap()).unwrap();
        // Model exactly the existing worker's successful master.write/drain
        // between the two empty-queue observations. Responses may originate
        // from the worker itself while the GUI validates /proc ownership.
        assert_eq!(shared.close_risk_with(||{
            assert!(shared.enqueue(b"response",RESPONSE_LIMIT));
            let mut q=mutex(&shared.commands);
            let n=q.input.len();
            assert_eq!(n,8);
            q.input.drain(..n);
            close_guard::SAFE
        }),close_guard::UNKNOWN);
        assert_eq!(shared.close_risk_with(||close_guard::SAFE),close_guard::SAFE);
        let oversized=vec![0;INPUT_LIMIT+1];
        assert_eq!(shared.close_risk_with(||{
            assert!(shared.enqueue(b"",0));
            assert!(!shared.enqueue(&oversized,0));
            assert!(shared.queue_resize(Size::new(90,25).unwrap()));
            close_guard::SAFE
        }),close_guard::SAFE);
        assert_eq!(shared.close_risk_with(||close_guard::RUNNING),close_guard::RUNNING);
        assert_eq!(shared.close_risk_with(||close_guard::UNKNOWN),close_guard::UNKNOWN);
        assert_eq!(shared.close_risk_with(||{
            assert!(shared.enqueue(b"late",0));
            shared.exited.store(true,Ordering::Release);
            close_guard::SAFE
        }),close_guard::SAFE);
    }

    #[test]
    fn close_risk_epoch_wrap_invalidates_snapshot(){
        let shared=Shared::new(Size::new(80,24).unwrap()).unwrap();
        mutex(&shared.commands).input_epoch=u64::MAX;
        assert_eq!(shared.close_risk_with(||{
            assert!(shared.enqueue(b"x",0));
            let mut q=mutex(&shared.commands);
            assert_eq!(q.input_epoch,0);
            q.input.drain(..1);
            close_guard::SAFE
        }),close_guard::UNKNOWN);
        assert_eq!(shared.close_input_epoch(),Some(0));
    }

    #[test]
    fn backpressure_growth_is_bounded_amortized_and_ordered() {
        let shared = Shared::new(Size::new(80, 24).unwrap()).unwrap();
        let mut growths = 0;
        let mut capacity = 0;
        for i in 0..INPUT_LIMIT {
            assert!(shared.enqueue(&[(i % 251) as u8], 0));
            let next = mutex(&shared.commands).input.capacity();
            if next != capacity {
                growths += 1;
                capacity = next;
            }
        }
        assert!(growths <= 7);
        assert_eq!(capacity, INPUT_LIMIT);
        assert!(!shared.enqueue(b"x", 0));
        assert!(shared.enqueue(b"response", RESPONSE_LIMIT));
        let commands = mutex(&shared.commands);
        assert!(commands.input.capacity() <= INPUT_LIMIT + RESPONSE_LIMIT);
        assert!(commands.input.iter().take(INPUT_LIMIT).copied().eq((0..INPUT_LIMIT).map(|i| (i % 251) as u8)));
        assert!(commands.input.iter().skip(INPUT_LIMIT).copied().eq(b"response".iter().copied()));
    }

    #[test]
    fn closed_worker_releases_pending_commands_before_exit_publication() {
        let size = Size::new(80, 24).unwrap();
        let shared = Shared::new(size).unwrap();
        assert!(shared.enqueue(&vec![b'x'; INPUT_LIMIT], 0));
        assert!(shared.queue_resize(size));
        shared.close_commands();
        // Exit status is deliberately still unpublished while child cleanup runs.
        assert!(!shared.exited.load(Ordering::Acquire));
        assert!(!shared.enqueue(b"late paste", 0));
        assert!(!shared.enqueue(b"late response", RESPONSE_LIMIT));
        assert!(!shared.queue_resize(size));
        let commands = mutex(&shared.commands);
        assert!(commands.input.is_empty());
        assert_eq!(commands.input.capacity(), 0);
        assert!(commands.resize.is_none());
    }
}

#[cfg(test)]
mod exited_history_tests {
    use super::*;
    use crate::history_selection::SelectOp;

    fn synthetic_history() -> (Arc<Shared>, Arc<Mutex<ghostty::Backend>>) {
        let size = Size::new(80, 24).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        let mut term = ghostty::Backend::new(size, 10000, shared.clone()).unwrap();
        // Populate before starting any PTY worker, so the normal 300ms
        // deadline cannot be serviced even on a heavily loaded test host.
        for n in 0..3000 {
            term.write(format!("history {n:04} 漢 é\r\n").as_bytes());
        }
        (shared, Arc::new(Mutex::new(term)))
    }

    fn snapshot(term: &mut ghostty::Backend) -> (Vec<MytermCell>, MytermSnapshot) {
        let size = term.viewport_size();
        let mut cells = vec![MytermCell::default(); (size.cols * size.rows) as usize];
        let mut meta = MytermSnapshot::default();
        assert_eq!(unsafe {
            term.snapshot(cells.as_mut_ptr(), cells.len(), &mut meta)
        }, cells.len());
        (cells, meta)
    }

    #[test]
    fn mailbox_bursts_share_one_wake_and_rearm_before_dispatch() {
        let size = Size::new(80,24).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        let mut term = ghostty::Backend::new(size,100,shared.clone()).unwrap();
        for visible in [false, true] {
            shared.set_render_interest(visible);
            shared.drain_ready();
            for _ in 0..512 {
                term.write(b"\x1b]52;c;YQ==\x07\x1b]2;first\x07\x1b]52;c;YWJj\x07\x1b]2;last\x07");
                shared.signal_render();
            }
            assert_eq!(shared.drain_ready(), 1 + u64::from(visible));
            assert_eq!(mutex(&shared.title).value, "last");
            assert_eq!(mutex(&shared.clipboard)[0].as_ref().unwrap().bytes, b"abc");
            // A replacement after drain but before the GUI takes the value
            // must supply the next edge, even for a hidden pane.
            term.write(b"\x1b]52;c;YQ==\x07");
            assert_eq!(shared.drain_ready(), 1);
            assert_eq!(mutex(&shared.clipboard)[0].take().unwrap().bytes, b"a");
            assert_eq!(shared.drain_ready(), 0);
        }
    }

    #[test]
    fn parked_render_interest_preserves_independent_mailbox_and_exit_edges() {
        let size = Size::new(80,24).unwrap();
        let shared = Arc::new(Shared::new(size).unwrap());
        let mut term = ghostty::Backend::new(size,100,shared.clone()).unwrap();
        let ready = || {
            let mut fd=libc::pollfd{fd:shared.ready.fd(),events:libc::POLLIN,revents:0};
            assert!(unsafe { libc::poll(&mut fd,1,0) }>=0);
            fd.revents & libc::POLLIN != 0
        };
        shared.drain_ready();shared.set_render_interest(false);
        assert!(term.write(b"parked output\r\n"));shared.signal_render();assert!(!ready());
        term.write(b"\x1b]2;private test title\x07");assert!(ready());shared.drain_ready();
        assert!(mutex(&shared.title).changed);
        term.write(b"\x07");assert!(ready());shared.drain_ready();
        assert!(!mutex(&shared.notices).pending.is_empty());
        term.write(b"\x1b]777;notify;Fixture;Complete\x07");assert!(ready());shared.drain_ready();
        assert!(mutex(&shared.notices).pending.iter().any(|n| n.kind==1&&n.title=="Fixture"&&n.body=="Complete"));
        term.write(b"\x1b]52;c;dGVzdA==\x07");assert!(ready());shared.drain_ready();
        assert!(mutex(&shared.clipboard)[0].is_some());
        shared.signal_render();assert!(!ready());
        shared.set_render_interest(true);assert!(ready());shared.drain_ready();
        shared.set_render_interest(true);assert!(!ready());
        shared.signal_render();assert!(ready());shared.drain_ready();
        let mut cells=vec![MytermCell::default();80*24];let mut meta=MytermSnapshot::default();
        assert_eq!(unsafe {term.snapshot(cells.as_mut_ptr(),cells.len(),&mut meta)},cells.len());
        // The render-cell ABI represents an ordinary ASCII space as ch=0.
        // Check the complete actual first-row output, not a string with a NUL.
        assert_eq!(cells[..13].iter().map(|cell| cell.ch).collect::<Vec<_>>(),
            b"parked\0output".iter().copied().map(u32::from).collect::<Vec<_>>());
        shared.set_render_interest(false);publish_exit(&shared,None);assert!(ready());
    }

    #[test]
    fn clipboard_lease_uses_owned_pty_and_retires_on_stop() {
        let mut s = MytermSession::new(Size::new(80,24).unwrap(), 0,
            Some(PathBuf::from("/")), Some("/bin/cat".into()), false).unwrap();
        assert!(s.clipboard_pty_verified);
        assert_eq!(unsafe { myterm_clipboard_shell(&s) }, s.shell_pid);
        s.request_stop();
        assert_eq!(unsafe { myterm_clipboard_shell(&s) }, 0);
        assert_eq!(unsafe { myterm_clipboard_shell(std::ptr::null()) }, 0);
        s.worker.take().unwrap().join().unwrap();
    }

    #[test]
    fn fractional_scroll_noop_preserves_view_and_counts_real_wakes() {
        fn count(wake:&Wake)->u64 {
            loop {
                let mut v=0u64;
                let n=unsafe{libc::read(wake.fd(),(&mut v as *mut u64).cast(),8)};
                if n==8{return v;}
                assert_eq!(n,-1);
                let error=io::Error::last_os_error().kind();
                if error==io::ErrorKind::Interrupted{continue;}
                assert_eq!(error,io::ErrorKind::WouldBlock);
                return 0;
            }
        }
        let (shared,terminal)=synthetic_history();
        let mut session=MytermSession{shared:shared.clone(),terminal:terminal.clone(),worker:None,
            shell_pid:0,clipboard_pty_verified:false,close_identity:None};
        let ptr=&mut session as *mut MytermSession;
        // Exact original viewport transition and selected synthetic text.
        unsafe{myterm_scroll_fraction(ptr,0,1);}
        let (cells,meta,generation,offset,due)={
            let mut b=mutex(&terminal);
            assert!(b.selection_apply(SelectOp::Start(0,0)));
            assert!(b.selection_apply(SelectOp::Extend(6,false)));
            assert_eq!(b.selection_copy().unwrap(),b"history");
            let (cells,meta)=snapshot(&mut b);
            assert!(meta.history_size>=2900);
            assert_eq!(meta.display_offset,meta.history_size);
            assert_eq!(b.selection_scroll_offset(),0);
            (cells,meta,b.selection_generation(),b.display_offset(),b.retained_compression_deadline())
        };
        let _=count(&shared.command);let _=count(&shared.ready);
        // Top edge repeats and sub-row rounding can produce the same target
        // through real scrollbar motion; invalid denominator was a no-op too.
        for _ in 0..256{unsafe{myterm_scroll_fraction(ptr,0,1);}}
        for _ in 0..128{unsafe{myterm_scroll_fraction(ptr,1,u32::MAX);}}
        for _ in 0..128{unsafe{myterm_scroll_fraction(ptr,1,0);}}
        let (commands,ready)=(count(&shared.command),count(&shared.ready));
        eprintln!("ACTUAL_MYTERM_FRACTION_NOOP_WAKES calls=512 command={commands} ready={ready}");
        assert_eq!((commands,ready),(0,0));
        {
            let mut b=mutex(&terminal);
            assert_eq!(b.selection_generation(),generation);
            assert_eq!(b.display_offset(),offset);
            assert_eq!(b.retained_compression_deadline(),due);
            let (after,actual)=snapshot(&mut b);
            assert_eq!(after,cells);
            assert_eq!((actual.cols,actual.rows,actual.history_size,actual.display_offset),
                (meta.cols,meta.rows,meta.history_size,meta.display_offset));
            assert_eq!(b.selection_copy().unwrap(),b"history");
        }
        let _=count(&shared.command);let _=count(&shared.ready);
        unsafe{myterm_scroll_fraction(ptr,1,2);}
        assert!(count(&shared.command)>=1);assert_eq!(count(&shared.ready),1);
        {
            let mut b=mutex(&terminal);
            assert_ne!(b.selection_generation(),generation);
            assert_eq!(b.selection_scroll_offset(),u64::from(meta.history_size)/2);
            assert_eq!(b.display_offset(),u64::from(meta.history_size)-u64::from(meta.history_size)/2);
            let (middle,_)=snapshot(&mut b);assert_ne!(middle,cells);
            assert_eq!(b.selection_copy().unwrap(),b"history");
        }
        let _=count(&shared.command);let _=count(&shared.ready);
        for _ in 0..2{
            // Explicit bottom (including an already-bottom repeat) retains
            // the original scroll admission and both readiness signals.
            unsafe{myterm_scroll_fraction(ptr,1,1);}
            assert!(count(&shared.command)>=1);assert_eq!(count(&shared.ready),1);
            assert_eq!(mutex(&terminal).display_offset(),0);
        }
        assert_eq!(mutex(&terminal).selection_copy().unwrap(),b"history");
        eprintln!("ACTUAL_MYTERM_FRACTION_PRESENTATION_SELECTION_AND_EXPLICIT_BOTTOM_PASS");
    }

    #[test]
    fn natural_exit_finishes_pending_cold_history_and_retains_selection() {
        let (shared, terminal) = synthetic_history();
        let (top, before) = {
            let mut b = mutex(&terminal);
            b.scroll_fraction(0, 1);
            assert!(b.selection_apply(SelectOp::Start(0, 0)));
            assert!(b.selection_apply(SelectOp::Extend(6, false)));
            assert_eq!(b.selection_copy().unwrap(), b"history");
            let (top, meta) = snapshot(&mut b);
            assert!(meta.history_size >= 2900);
            b.scroll(None);
            let before = b.memory().unwrap();
            assert_eq!(before.compressed_pages, 0);
            (top, before)
        };
        // An actual PTY child that immediately exits, with no interactive
        // shell, command, startup file, user terminal or user data.
        let size = Size::new(80, 24).unwrap();
        let (master, child) = spawn_pty(size, Some(PathBuf::from("/")), Some("/bin/false".into())).unwrap();
        let s = shared.clone();
        let t = terminal.clone();
        let handle = thread::Builder::new().stack_size(256 * 1024).spawn(move || {
            worker(master, child, s, t, size);
        }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !handle.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        if !handle.is_finished() {
            shared.stop.store(true, Ordering::Release);
            shared.command.signal();
            panic!("Exited PTY worker did not finish its bounded maintenance");
        }
        handle.join().unwrap();
        assert!(shared.exited.load(Ordering::Acquire));
        assert_eq!(shared.exit_code.load(Ordering::Acquire), 1);
        let mut b = mutex(&terminal);
        let after = b.memory().unwrap();
        assert_eq!(after.compression_supported, 1, "pinned native compression required");
        // The fixture has many cold pages and no foreground render
        // contention; the abandoned-deadline implementation leaves
        // nearly all of them resident.
        assert!(after.compressed_pages > before.compressed_pages + 3);
        assert!(after.resident_bytes < before.resident_bytes);
        b.scroll_fraction(0, 1);
        let (again, meta) = snapshot(&mut b);
        assert_eq!(meta.exited, 1);
        assert!(meta.history_size >= 2900);
        assert_eq!(again, top);
        assert_eq!(b.selection_copy().unwrap(), b"history");
        b.resize(Size::new(100, 30).unwrap()).unwrap();
        assert_eq!(b.selection_copy().unwrap(), b"history");
        b.scroll(None);
        // PTY worker has joined. Reflow restored/rebuilt cold pages, and
        // subsequent viewport activity must admit fresh compression without
        // any remaining PTY event consumer.
        let inflated = b.memory().unwrap();
        assert!(b.retained_compression_deadline().is_some());
        assert!(shared.retained_maintenance.load(Ordering::Acquire));
        shared.drain_ready();
        drop(b);
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let b = mutex(&terminal);
            if b.retained_compression_deadline().is_none()
                && !shared.retained_maintenance.load(Ordering::Acquire)
            {
                let recompressed = b.memory().unwrap();
                assert_eq!(inflated.compression_supported, 1);
                assert_eq!(recompressed.compression_supported, 1);
                assert!(recompressed.compressed_pages > inflated.compressed_pages + 3);
                assert!(recompressed.resident_bytes < inflated.resident_bytes);
                break;
            }
            assert!(Instant::now() < deadline, "retained exited history did not settle");
            drop(b);
            thread::sleep(Duration::from_millis(10));
        }
        let mut fd = libc::pollfd { fd: shared.ready.fd(), events: libc::POLLIN, revents: 0 };
        assert_eq!(unsafe { libc::poll(&mut fd, 1, 0) }, 0, "maintenance must not wake Qt");

        // History selection remains exact after the later maintenance.
        // Close the retained pane while a new compression job is pending;
        // it may not decode/hold the pane after logical retirement.
        let session = MytermSession {
            shared: shared.clone(), terminal: terminal.clone(), worker: None,
            shell_pid: 0, clipboard_pty_verified: false, close_identity: None,
        };
        {
            let mut b = mutex(&terminal);
            b.scroll_fraction(0, 1);
            assert_eq!(b.selection_copy().unwrap(), b"history");
            b.resize(Size::new(80, 24).unwrap()).unwrap();
            b.scroll(None);
            assert!(b.retained_compression_deadline().is_some());
            assert!(shared.retained_maintenance.load(Ordering::Acquire));
            let closing = b.memory().unwrap();
            session.request_stop();
            assert!(!shared.retained_maintenance.load(Ordering::Acquire));
            drop(b);
            thread::sleep(Duration::from_millis(350));
            let closed = mutex(&terminal).memory().unwrap();
            assert_eq!(closed.resident_bytes, closing.resident_bytes);
            assert_eq!(closed.compressed_pages, closing.compressed_pages);
        }
        let weak = Arc::downgrade(&terminal);
        drop(session);
        drop(terminal);
        let deadline = Instant::now() + Duration::from_secs(1);
        while weak.upgrade().is_some() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(weak.upgrade().is_none(), "closed pane retained by maintenance");
    }

    #[test]
    fn final_history_skips_busy_or_retired_panes() {
        let (shared, terminal) = synthetic_history();
        shared.close_commands();
        publish_exit(&shared, None);
        shared.drain_ready();
        let weak = Arc::downgrade(&terminal);
        // Holding the same lock would deadlock an unconditional lock.
        // Bounded try_lock retries give up without any viewport mutation.
        let b = mutex(&terminal);
        let before = b.memory().unwrap();
        compact_retained_history(&shared, weak.clone());
        assert_eq!(b.memory().unwrap().resident_bytes, before.resident_bytes);
        drop(b);
        shared.stop.store(true, Ordering::Release);
        compact_retained_history(&shared, weak.clone());
        assert_eq!(mutex(&terminal).memory().unwrap().resident_bytes, before.resident_bytes);
        drop(terminal);
        assert!(weak.upgrade().is_none());
        compact_retained_history(&shared, weak);
        let mut fd = libc::pollfd { fd: shared.ready.fd(), events: libc::POLLIN, revents: 0 };
        assert_eq!(unsafe { libc::poll(&mut fd, 1, 0) }, 0);
    }
}

#[cfg(test)]
mod burst_test;
