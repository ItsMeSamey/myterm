//! Optional MyWM active PTY registration. No clipboard content or protocol
//! privilege is transferred by this hint. The compositor authenticates the
//! sending socket peer and validates the foreground job against live /proc.
use std::{
    ffi::OsStr,
    mem::{offset_of, zeroed},
    os::{fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd}, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    sync::{OnceLock, atomic::{AtomicU64, Ordering}},
};

static NEXT_SEQUENCE: AtomicU64 = AtomicU64::new(1);
static CONTROL_SOCKET: OnceLock<Option<PathBuf>> = OnceLock::new();

fn control_path(runtime: &OsStr, display: &OsStr) -> Option<PathBuf> {
    let display = display.to_str()?;
    let runtime = Path::new(runtime);
    if !runtime.is_absolute() || display.is_empty() || display.contains('/') || display.contains('\0') {
        return None;
    }
    Some(runtime.join(format!("mywm-{display}.ctl")))
}

fn packet(shell_pid: u32, seq: u64) -> String {
    format!("{{\"action\":\"clipboard-pane\",\"seq\":{seq},\"shell_pid\":{shell_pid}}}\n")
}

fn open_lease(path: &Path, message: &str) -> Option<OwnedFd> {
    // AF_UNIX uses a short pathname; the nonblocking socket avoids waiting
    // on a saturated compositor accept queue. A lost hint fails closed.
    let bytes = path.as_os_str().as_bytes();
    let mut addr: libc::sockaddr_un = unsafe { zeroed() };
    if bytes.is_empty() || bytes.len() >= addr.sun_path.len() || bytes.contains(&0) {
        return None;
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (dst, byte) in addr.sun_path.iter_mut().zip(bytes) {
        *dst = *byte as libc::c_char;
    }
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0) };
    if raw < 0 { return None; }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let len = (offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    if unsafe { libc::connect(fd.as_raw_fd(), (&addr as *const libc::sockaddr_un).cast(), len) } != 0 {
        return None;
    }
    let n = unsafe { libc::send(fd.as_raw_fd(), message.as_ptr().cast(), message.len(), libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
    // The caller keeps this exact socket open after the ACK. Closing it is
    // an immediate revocation, even if a replacement request is lost.
    (n == message.len() as isize).then_some(fd)
}

pub(super) fn publish(shell_pid: u32) -> libc::c_int {
    let path = CONTROL_SOCKET.get_or_init(|| {
        control_path(&std::env::var_os("XDG_RUNTIME_DIR")?, &std::env::var_os("WAYLAND_DISPLAY")?)
    });
    let Some(path) = path else { return -1; };
    if shell_pid == 0 { return -1; }
    let seq = NEXT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    open_lease(path, &packet(shell_pid, seq)).map_or(-1, OwnedFd::into_raw_fd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::{BufRead, BufReader, Read, Write}, os::unix::net::{UnixListener, UnixStream}};
    #[test]
    fn clipboard_hint_path_and_private_socket() {
        assert!(control_path(OsStr::new("relative"), OsStr::new("wayland-1")).is_none());
        assert!(control_path(OsStr::new("/run/user/123"), OsStr::new("../other")).is_none());
        assert_eq!(control_path(OsStr::new("/run/user/123"), OsStr::new("wayland-1")).unwrap(),PathBuf::from("/run/user/123/mywm-wayland-1.ctl"));
        let mut path = std::env::temp_dir().join(format!("myterm-clipboard-{}-{}",
            std::process::id(), NEXT_SEQUENCE.fetch_add(1, Ordering::Relaxed)));
        // Unique owned directory: no cleanup of foreign files or real WM socket.
        std::fs::create_dir(&path).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup { fn drop(&mut self) { let _=std::fs::remove_dir_all(&self.0); } }
        let _cleanup = Cleanup(path.clone());
        path.push("fixture.ctl");
        let l = UnixListener::bind(&path).unwrap();
        for (pid, seq) in [(123, 1), (456, 2)] {
            let message = packet(pid, seq);
            let mut lease = UnixStream::from(open_lease(&path, &message).unwrap());
            let (mut peer, _) = l.accept().unwrap();
            let mut received = String::new();
            BufReader::new(&mut peer).read_line(&mut received).unwrap();
            assert_eq!(received,message);
            assert_eq!(received,format!("{{\"action\":\"clipboard-pane\",\"seq\":{seq},\"shell_pid\":{pid}}}\n"));
            peer.write_all(b"{\"ok\":true}\n").unwrap();
            let mut ack = [0;12];
            lease.read_exact(&mut ack).unwrap();
            assert_eq!(&ack,b"{\"ok\":true}\n");
            // No extra messages, no EOF until active pane is revoked.
            peer.set_nonblocking(true).unwrap();
            let mut byte = [0];
            assert_eq!(peer.read(&mut byte).unwrap_err().kind(),std::io::ErrorKind::WouldBlock);
            lease.shutdown(std::net::Shutdown::Both).unwrap();
            assert_eq!(peer.read(&mut byte).unwrap(),0);
        }
        // A parallel PTY fork can hold the CLOEXEC listener until exec.
        // Shut down the socket itself before testing refused connections.
        let inherited = l.try_clone().unwrap();
        assert_eq!(unsafe { libc::shutdown(l.as_raw_fd(), libc::SHUT_RDWR) }, 0);
        drop(l);
        assert!(open_lease(&path, &packet(123,3)).is_none());
        drop(inherited);
    }
}
