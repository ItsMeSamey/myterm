use myterm_core::*;
use std::{
    ffi::CString,
    thread,
    time::{Duration, Instant},
};
struct Session(*mut MytermSession);
impl Session {
    fn new(c: u32, r: u32, h: u32) -> Self {
        let sh = CString::new("/bin/sh").unwrap();
        let p = unsafe { myterm_new(c, r, h, std::ptr::null(), sh.as_ptr()) };
        assert!(!p.is_null());
        Self(p)
    }
    fn input(&self, b: &[u8]) {
        assert_eq!(unsafe { myterm_input(self.0, b.as_ptr(), b.len()) }, 1);
    }
    fn snap(&self) -> (MytermSnapshot, Vec<MytermCell>) {
        unsafe {
            let mut m = MytermSnapshot::default();
            let mut v = vec![
                MytermCell::default();
                myterm_snapshot(self.0, std::ptr::null_mut(), 0, &mut m)
            ];
            loop {
                let n = myterm_snapshot(self.0, v.as_mut_ptr(), v.len(), &mut m);
                if n <= v.len() {
                    v.truncate(n);
                    return (m, v);
                }
                v.resize(n, MytermCell::default());
            }
        }
    }
    fn wait(
        &self,
        label: &str,
        mut predicate: impl FnMut(&MytermSnapshot, &[MytermCell]) -> bool,
    ) -> (MytermSnapshot, Vec<MytermCell>) {
        let end = Instant::now() + Duration::from_secs(4);
        loop {
            unsafe { myterm_drain(self.0) };
            let (m, v) = self.snap();
            if predicate(&m, &v) {
                return (m, v);
            }
            assert!(
                Instant::now() < end,
                "timeout {label}: {:?} {}",
                m,
                text(&m, &v)
            );
            let mut fd = libc::pollfd {
                fd: unsafe { myterm_fd(self.0) },
                events: libc::POLLIN,
                revents: 0,
            };
            unsafe { libc::poll(&mut fd, 1, 50) };
        }
    }
    fn ready(&self) {
        self.input(b"stty -echo; printf '\\n\\122\\105\\101\\104\\131\\n'\n");
        self.wait("ready", |m, v| text(m, v).contains("READY"));
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        unsafe { myterm_free(self.0) }
    }
}
fn text(m: &MytermSnapshot, v: &[MytermCell]) -> String {
    let mut s = String::new();
    for row in v.chunks(m.cols as usize) {
        for cell in row {
            s.push(
                char::from_u32(cell.ch)
                    .filter(|c| *c != '\0')
                    .unwrap_or(' '),
            );
        }
        s.push('\n');
    }
    s
}
#[test]
fn actual_pty_color_modes_resize_scroll_response_and_exit() {
    let s = Session::new(80, 25, 64);
    s.ready();
    s.input("printf '\\033[31mR\\033[0m漢é\\n\\033[?2004h'\n".as_bytes());
    s.wait("colored", |m, v| {
        v.iter().any(|c| c.ch == 'R' as u32 && c.fg == 0xcc6666)
            && v.iter().any(|c| c.ch == '漢' as u32 && c.flags & 16 != 0)
            && v.iter()
                .any(|c| c.ch == 'e' as u32 && c.combining[0] == 0x301)
            && m.mode & 4 != 0
    });
    assert_eq!(unsafe { myterm_resize(s.0, 40, 12) }, 1);
    s.wait("resize", |m, _| m.cols == 40 && m.rows == 12);
    s.input(b"stty size\n");
    s.wait("winsize", |m, v| text(m, v).contains("12 40"));
    s.input(b"i=0; while [ $i -lt 200 ]; do printf 'row%03d\\n' \"$i\"; i=$((i+1)); done; printf '\\104\\117\\116\\105\\n'\n");
    let (m, _) = s.wait("scrollback", |m, v| {
        text(m, v).contains("DONE") && m.history_size >= 20
    });
    assert!(m.history_size <= 64 + 512);
    unsafe { myterm_scroll(s.0, 20) };
    let (m, _) = s.snap();
    assert_eq!(m.display_offset, 20);
    assert_eq!(m.cursor_shape, 0);
    unsafe { myterm_scroll_bottom(s.0) };
    assert_eq!(s.snap().0.display_offset, 0);
    s.input(b"stty raw -echo; printf '\\033[H\\033[6n'; dd bs=1 count=6 2>/dev/null | od -An -tx1; stty sane -echo\n");
    s.wait("DSR response", |m, v| {
        text(m, v).contains("1b 5b 31 3b 31 52")
    });
    s.input(b"exit 7\n");
    let (m, _) = s.wait("natural exit", |m, _| m.exited != 0);
    assert_eq!(m.exit_code, 7);
}
/// Real installed ncurses/less regression, not a simulated escape stream.
/// Run in the private PTY harness on a host with infocmp, tput and less.
#[test]
#[ignore = "requires installed ncurses and less; run explicitly in the private PTY fixture"]
fn actual_terminfo_and_less_interactive_pager() {
    let s = Session::new(80, 25, 64);
    s.ready();
    s.input(b"if [ \"$TERM\" = xterm-256color ] && command -v infocmp >/dev/null && command -v tput >/dev/null && command -v less >/dev/null && infocmp \"$TERM\" >/dev/null 2>&1 && [ \"$(tput colors)\" = 256 ] && tput clear >/dev/null && tput el >/dev/null && tput cup 1 2 >/dev/null; then printf '\\nTERMINFO_OK\\n'; else printf '\\nTERMINFO_FAIL\\n'; fi\n");
    let (m, v) = s.wait("real terminfo", |m, v| {
        let screen = text(m, v);
        screen.contains("TERMINFO_OK") || screen.contains("TERMINFO_FAIL")
    });
    assert!(text(&m, &v).contains("TERMINFO_OK"), "missing tools, terminfo or required capabilities");

    // More than a full page, so less must take interactive input. Suppress
    // inherited user key/history/open hooks; no user file or terminal is used.
    s.input(b"i=0; while [ $i -lt 120 ]; do printf 'myterm-page-%03d\\n' \"$i\"; i=$((i+1)); done | env -u LESS -u LESSOPEN -u LESSCLOSE LESSSECURE=1 LESSHISTFILE=- LESSKEYIN=/dev/null LESSKEY=/dev/null less -X; rc=$?; printf '\\nPAGER_EXIT=%d\\n' \"$rc\"\n");
    let (m, v) = s.wait("interactive less or terminal warning", |m, v| {
        let screen = text(m, v);
        screen.contains("myterm-page-000") || screen.contains("terminal is not fully functional")
            || screen.contains("PAGER_EXIT=")
    });
    let screen = text(&m, &v);
    assert!(!screen.contains("terminal is not fully functional"), "{screen}");
    assert!(screen.contains("myterm-page-000") && !screen.contains("PAGER_EXIT="), "{screen}");
    s.input(b" ");
    s.wait("less page down", |m, v| text(m, v).contains("myterm-page-030"));
    s.input(b"q");
    let (m, v) = s.wait("less quit", |m, v| text(m, v).contains("PAGER_EXIT="));
    assert!(text(&m, &v).contains("PAGER_EXIT=0"));
    s.input(b"exit 0\n");
    let (m, _) = s.wait("shell exit after pager", |m, _| m.exited != 0);
    assert_eq!(m.exit_code, 0);
}

#[test]
fn idle_and_interrupt_job_and_reap() {
    let s = Session::new(80, 25, 32);
    s.ready();
    s.input(b"sleep 10\n");
    thread::sleep(Duration::from_millis(100));
    s.input(&[3]);
    s.input(b"printf '\\111\\116\\124\\122\\n'\n");
    s.wait("ctrl-c foreground job", |m, v| text(m, v).contains("INTR"));
    s.input(b"trap '' HUP; printf 'PID%uEND\\n' \"$$\"\n");
    let (m, v) = s.wait("shell pid", |m, v| {
        text(m, v).contains("PID") && text(m, v).contains("END")
    });
    let record = text(&m, &v);
    let pid: libc::pid_t = record
        .split("PID")
        .nth(1)
        .unwrap()
        .split("END")
        .next()
        .unwrap()
        .parse()
        .unwrap();
    thread::sleep(Duration::from_millis(100));
    unsafe { myterm_drain(s.0) };
    let mut fd = libc::pollfd {
        fd: unsafe { myterm_fd(s.0) },
        events: libc::POLLIN,
        revents: 0,
    };
    assert_eq!(
        unsafe { libc::poll(&mut fd, 1, 100) },
        0,
        "idle notification"
    );
    let big = vec![b'x'; 65537];
    assert_eq!(unsafe { myterm_input(s.0, big.as_ptr(), big.len()) }, 0);
    let start = Instant::now();
    drop(s);
    assert!(start.elapsed() < Duration::from_millis(150));
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if unsafe { libc::kill(pid, 0) } == -1 {
            assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
            break;
        }
        assert!(Instant::now() < deadline, "retired shell was not reaped");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn retire_worker_reaps_hup_ignoring_shell() {
    let s = Session::new(80, 25, 32);
    s.ready();
    s.input(b"trap '' HUP; printf 'RETIRE%uEND\\n' \"$$\"; while :; do sleep 1; done\n");
    let (m, v) = s.wait("retire shell pid", |m, v| text(m, v).contains("RETIRE") && text(m, v).contains("END"));
    let record = text(&m, &v);
    let pid: libc::pid_t = record.split("RETIRE").nth(1).unwrap().split("END").next().unwrap().parse().unwrap();
    // Kick retirement at the same ownership boundary as the Qt view.
    unsafe { myterm_stop(s.0) };
    let start = Instant::now();
    drop(s);
    assert!(start.elapsed() < Duration::from_millis(150));
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if unsafe { libc::kill(pid, 0) } == -1 {
            assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
            break;
        }
        assert!(Instant::now() < deadline, "retired shell was not reaped");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn installed_kitten_detects_stream_graphics() {
    if !std::path::Path::new("/usr/bin/kitten").is_file() {
        eprintln!("optional installed kitten not available");
        return;
    }
    let s = Session::new(80, 25, 100);
    assert_eq!(unsafe { myterm_set_cell_size(s.0, 8, 16) }, 1);
    s.ready();
    s.input(b"/usr/bin/kitten icat --detect-support --detection-timeout=2; printf '\\104\\105\\124\\105\\103\\124=%s\\n' \"$?\"\n");
    let (m, v) = s.wait("kitten queried real terminal", |m, v| {
        text(m, v).contains("DETECT=")
    });
    let reply = text(&m, &v);
    assert!(reply.contains("DETECT=0"), "{reply}");
    assert!(reply.contains("stream"), "{reply}");
    let path = std::env::current_dir()
        .unwrap()
        .join(".tmp")
        .join(format!("kitten-pixel-{}.png", std::process::id()));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    struct Remove(std::path::PathBuf);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _remove = Remove(path.clone());
    {
        let f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap();
        let mut enc = png::Encoder::new(f, 2, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[
            17, 231, 73, 255, 17, 231, 73, 255, 17, 231, 73, 255, 17, 231, 73, 255,
        ])
        .unwrap();
    }
    let quoted = format!("'{}'", path.display().to_string().replace("'", "'\"'\"'"));
    let cmd = format!(
        "/usr/bin/kitten icat --transfer-mode stream --place 2x1@1x1 {}; printf '\\104\\122\\101\\127=%s\\n' \"$?\"\n",
        quoted
    );
    s.input(cmd.as_bytes());
    let (m, v) = s.wait("kitten drew real image", |m, v| {
        text(m, v).contains("DRAW=")
    });
    let reply = text(&m, &v);
    assert!(reply.contains("DRAW=0"), "{reply}");
    let mut matched = false;
    unsafe extern "C" fn check(p: *mut std::ffi::c_void, img: *const MytermImage) {
        let image = unsafe { &*img };
        if image.len >= 3 && !image.pixels.is_null() {
            let b = unsafe { std::slice::from_raw_parts(image.pixels, 3) };
            if b == [17, 231, 73] {
                unsafe { *p.cast::<bool>() = true };
            }
        }
    }
    for layer in 0..3 {
        unsafe {
            myterm_visit_images(s.0, layer, Some(check), (&mut matched as *mut bool).cast());
        }
    }
    assert!(matched, "kitten's rendered placement not found");
}

#[test]
fn active_directory_and_foreground_codex_detection() {
    let s = Session::new(80, 25, 64);
    s.ready();
    s.input(b"cd /usr; printf '\\103\\127\\104\\105\\116\\104\\n'\n");
    s.wait("cd done", |m, v| text(m, v).contains("CWDEND"));
    let mut path = [0u8; 4096];
    let n = unsafe { myterm_cwd(s.0, path.as_mut_ptr(), path.len()) };
    assert_eq!(&path[..n], b"/usr");
    assert_eq!(unsafe { myterm_foreground_codex(s.0) }, 0);
    // Use a stand-in executable with the exact name, never launch a real Codex.
    let dir = std::env::current_dir()
        .unwrap()
        .join(".tmp")
        .join(format!("codex-fixture-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    struct Remove(std::path::PathBuf);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Remove(dir.clone());
    let fake = dir.join("codex");
    std::fs::copy("/usr/bin/sleep", &fake).unwrap();
    let cmd = format!(
        "'{}' 5\n",
        fake.display().to_string().replace("'", "'\"'\"'")
    );
    s.input(cmd.as_bytes());
    let deadline = Instant::now() + Duration::from_secs(2);
    while unsafe { myterm_foreground_codex(s.0) } == 0 {
        assert!(Instant::now() < deadline, "foreground Codex detection");
        thread::sleep(Duration::from_millis(10));
    }
    s.input(&[3]);
    s.input(b"printf '\\122\\105\\124\\125\\122\\116\\n'\n");
    s.wait("shell resumed", |m, v| text(m, v).contains("RETURN"));
    assert_eq!(unsafe { myterm_foreground_codex(s.0) }, 0);
}
