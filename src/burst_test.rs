//! Synthetic raw PTY only. No desktop, shell startup files or system clipboard.
use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn burst_resize_focus_and_visible_snapshot_progress() {
    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let path = std::env::temp_dir().join(format!("myterm-burst-{}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    let root = Scratch(path);
    let child = root.0.join("producer");
    std::fs::write(
        &child,
        r#"#!/usr/bin/python3 -I
import os, tty, select
tty.setraw(0)
def send(data):
    view = memoryview(data)
    while view:
        view = view[os.write(1, view):]
send(b'\x1b[?1004h')
block = (b'\x1b[32m' + b'x'*70 + b'\x1b[0m\r\n') * 128
for i in range(256):
    send(block)
    if i % 16 == 0:
        send(b'\x1b]52;c;YWJj\x07\x1b]52;c;ZGVm\x07')
send(b'\x1b[2J\x1b[HREADY')
buf = b''
while b'!' not in buf:
    assert select.select([0], [], [], 5)[0]
    buf += os.read(0, 4096)
assert b'\x1b[O\x1b[I' in buf
send(b'\x1b[2J\x1b[HDONE')
"#,
    )
    .unwrap();
    std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o700)).unwrap();
    let s = MytermSession::new(
        Size::new(96, 32).unwrap(),
        1000,
        Some(root.0.clone()),
        Some(child.to_string_lossy().into_owned()),
        false,
    )
    .unwrap();
    let ptr = (&s as *const MytermSession).cast_mut();
    let mut cells = vec![MytermCell::default(); 112 * 32];
    let mut meta = MytermSnapshot::default();
    let mut damage = [0; 4];
    let mut spans = [MytermDamageSpan::default(); 256];
    let mut image = MytermImageDamage::default();
    let mut store = std::ptr::null_mut();
    let start = Instant::now();
    let mut sent = false;
    let mut frames = 0;
    let mut busy = 0;
    let mut samples = Vec::new();
    let mut last = start;
    let mut gap = Duration::ZERO;
    loop {
        assert!(start.elapsed() < Duration::from_secs(12));
        let mut fd = libc::pollfd {
            fd: s.shared.ready.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut fd, 1, 3000) }, 1, "lost readiness");
        s.shared.ready.drain();
        let begin = Instant::now();
        let n = unsafe {
            myterm_try_snapshot_update_graphemes(
                ptr,
                cells.as_mut_ptr(),
                cells.len(),
                &mut meta,
                meta.cols,
                meta.rows,
                damage.as_mut_ptr(),
                spans.as_mut_ptr(),
                image.revision,
                &mut image,
                &mut store,
                0,
                96,
                32,
            )
        };
        samples.push(begin.elapsed());
        if n == usize::MAX {
            busy += 1;
            continue;
        }
        assert_eq!(n, (meta.cols * meta.rows) as usize);
        gap = gap.max(last.elapsed());
        last = Instant::now();
        frames += 1;
        let starts = |text: &[u8]| cells.iter().zip(text).all(|(c, b)| c.ch == u32::from(*b));
        if meta.exited != 0 {
            assert_eq!(meta.exit_code, 0);
            assert!(starts(b"DONE"));
            assert_eq!(unsafe { myterm_close_risk(ptr) }, close_guard::SAFE);
            assert_eq!((meta.cursor_col, meta.cursor_row), (4, 0));
            break;
        }
        if !sent && starts(b"READY") {
            assert_ne!(unsafe { myterm_close_risk(ptr) }, close_guard::SAFE);
            assert_eq!(
                mutex(&s.shared.clipboard)[0].as_ref().unwrap().bytes,
                b"def"
            );
            unsafe {
                pane_ui::myterm_pane_focus_report(ptr, 0);
                pane_ui::myterm_pane_focus_report(ptr, 1);
            }
            assert!(s.shared.enqueue(b"!", 0));
            sent = true;
        } else if !sent && frames <= 16 {
            unsafe {
                myterm_scroll(ptr, 3);
                myterm_scroll_bottom(ptr);
                for i in 0..64 {
                    assert_eq!(myterm_resize(ptr, 96 + i % 17, 32), 1);
                }
                assert_eq!(myterm_resize(ptr, 96, 32), 1);
            }
        }
    }
    unsafe { grapheme_view::myterm_graphemes_free(store) };
    assert!(sent);
    samples.sort_unstable();
    eprintln!(
        "burst frames={frames} busy={busy} snapshot_p95={:?} max_gap={gap:?} total={:?}",
        samples[samples.len() * 95 / 100],
        start.elapsed()
    );
}

#[test]
fn resize_burst_has_one_edge_until_worker_takes_geometry() {
    let size = Size::new(80, 24).unwrap();
    let shared = Arc::new(Shared::new(size).unwrap());
    let mut session = MytermSession {
        terminal: Arc::new(Mutex::new(
            ghostty::Backend::new(size, 100, shared.clone()).unwrap(),
        )),
        shared: shared.clone(),
        worker: None,
        shell_pid: 123,
        clipboard_pty_verified: false,
        close_identity: None,
    };
    let count = || {
        let mut value = 0u64;
        let n = unsafe { libc::read(shared.command.fd(), (&mut value as *mut u64).cast(), 8) };
        if n < 0 {
            assert_eq!(io::Error::last_os_error().kind(), io::ErrorKind::WouldBlock);
        }
        value
    };
    for i in 0..512 {
        assert!(shared.queue_resize(Size::new(80 + i % 32, 24).unwrap()));
        assert_eq!(
            unsafe { myterm_set_cell_size(&mut session, 9 + i % 4, 17) },
            1
        );
    }
    assert_eq!(count(), 1);
    assert!(shared.queue_resize(Size::new(120, 30).unwrap()));
    assert_eq!(count(), 0);
    assert!(mutex(&shared.commands).take_resize(size) == Size::new(120, 30));
    assert_eq!(shared.cell_pixels(), (12, 17));
    assert_eq!(unsafe { myterm_set_cell_size(&mut session, 9, 18) }, 1);
    assert!(shared.queue_resize(size));
    assert_eq!(count(), 1);
    assert!(mutex(&shared.commands).take_resize(size) == Some(size));
}
