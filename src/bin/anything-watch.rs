//! anything-watch: the root half of live updates.
//!
//! Watches every indexed file system with fanotify and tells the Anything app that
//! *something* changed; the app rebuilds its index (debounced), so no event payload is
//! ever resolved. Started by the app through pkexec: `anything-watch --socket <path>`.
//! Exits when the app goes away (its socket closes or its writes fail) or when its parent
//! (pkexec) is killed. Never writes to the file system, never spawns anything.

use anything::index::mounts;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Events that change what the index contains. Content writes (FAN_MODIFY) and attribute
/// changes do not: the index stores names only, and size/date are read lazily.
const WATCH_MASK: u64 =
    libc::FAN_CREATE | libc::FAN_DELETE | libc::FAN_MOVE | libc::FAN_DELETE_SELF | libc::FAN_MOVE_SELF;

/// Mark newly mounted file systems this often; the poll loop wakes every 5 s anyway.
const REFRESH: Duration = Duration::from_secs(60);

fn main() {
    let socket = std::env::args()
        .position(|a| a == "--socket")
        .and_then(|i| std::env::args().nth(i + 1));
    let Some(socket) = socket else {
        eprintln!("usage: anything-watch --socket <path>");
        std::process::exit(2);
    };

    // The app listens before it starts us; retry briefly in case of a race.
    let mut conn = None;
    for _ in 0..20 {
        match UnixStream::connect(&socket) {
            Ok(c) => {
                conn = Some(c);
                break;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    let Some(mut conn) = conn else {
        eprintln!("cannot connect to {socket}: is Anything running?");
        std::process::exit(1);
    };

    let mut fd = match fan_open(false) {
        Some(fd) => fd,
        None => {
            let e = std::io::Error::last_os_error();
            eprintln!("fanotify_init failed ({e}); live updates need root — is this running under pkexec?");
            std::process::exit(1);
        }
    };

    let (roots, _) = mounts();
    let mut marked = Vec::new();
    let mut n = mark_mounts(fd, &roots, &mut marked, false);
    if n == 0 {
        // Name-change events on a filesystem mark need file handles: modern kernels reject
        // the mark with EINVAL unless the group was opened with FAN_REPORT_FID. Reopen and retry.
        unsafe { libc::close(fd) };
        fd = match fan_open(true) {
            Some(fd) => fd,
            None => {
                let e = std::io::Error::last_os_error();
                eprintln!("fanotify_init with FAN_REPORT_FID failed ({e}); the kernel may be too old for live updates");
                std::process::exit(1);
            }
        };
        n = mark_mounts(fd, &roots, &mut marked, true);
    }
    if n == 0 {
        eprintln!("could not mark any file system for fanotify; giving up");
        std::process::exit(1);
    }

    let parent = unsafe { libc::getppid() };
    let conn_fd = conn.as_raw_fd();
    let mut pollfds = [
        libc::pollfd { fd, events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: conn_fd, events: libc::POLLIN, revents: 0 },
    ];
    let mut buf = [0u8; 65536];
    let mut last_refresh = Instant::now();
    loop {
        // 5 s ticks: notice a killed pkexec parent and newly mounted file systems.
        let rc = unsafe { libc::poll(pollfds.as_mut_ptr(), 2, 5000) };
        if rc < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if unsafe { libc::getppid() } != parent {
            break; // pkexec was killed: the app is stopping us
        }
        if pollfds[0].revents & libc::POLLIN != 0 {
            // Read the whole batch; one tick per batch is enough, the app debounces.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                if conn.write_all(b"e\n").is_err() {
                    break; // the app went away
                }
            } else if n < 0 {
                let e = std::io::Error::last_os_error();
                if e.raw_os_error() != Some(libc::EAGAIN) && e.kind() != ErrorKind::WouldBlock {
                    break;
                }
            }
        }
        if pollfds[1].revents & libc::POLLIN != 0 {
            let mut probe = [0u8; 1];
            match conn.read(&mut probe) {
                Ok(0) | Err(_) => break, // the app closed the socket
                Ok(_) => {}              // anything the app sends is ignored
            }
        }
        if last_refresh.elapsed() >= REFRESH {
            last_refresh = Instant::now();
            let (roots, _) = mounts();
            mark_mounts(fd, &roots, &mut marked, true);
        }
    }
    unsafe { libc::close(fd) };
}

/// Opens a fanotify group; `fid` adds the file-handle reporting flags that filesystem
/// marks with name-change events require.
fn fan_open(fid: bool) -> Option<libc::c_int> {
    let mut flags = libc::FAN_CLASS_NOTIF | libc::FAN_CLOEXEC | libc::FAN_NONBLOCK;
    if fid {
        flags |= libc::FAN_REPORT_FID | libc::FAN_REPORT_DIR_FID;
    }
    let fd = unsafe {
        libc::fanotify_init(flags, (libc::O_RDONLY | libc::O_CLOEXEC) as libc::c_uint)
    };
    if fd < 0 {
        None
    } else {
        Some(fd)
    }
}

/// Marks every root not marked yet; returns how many were newly marked. A mount that
/// refuses marks (some network file systems) is skipped — with `verbose`, a warning —
/// the periodic rescan still covers it.
fn mark_mounts(fd: libc::c_int, roots: &[PathBuf], marked: &mut Vec<PathBuf>, verbose: bool) -> usize {
    let mut n = 0;
    for root in roots {
        if marked.iter().any(|m| m == root) {
            continue;
        }
        // File names are bytes; a NUL cannot occur in a Linux path, but be safe.
        let Ok(path) = std::ffi::CString::new(root.as_os_str().as_bytes()) else { continue };
        let rc = unsafe {
            libc::fanotify_mark(
                fd,
                libc::FAN_MARK_ADD | libc::FAN_MARK_FILESYSTEM,
                WATCH_MASK,
                libc::AT_FDCWD,
                path.as_ptr(),
            )
        };
        if rc == 0 {
            marked.push(root.clone());
            n += 1;
        } else if verbose {
            eprintln!(
                "cannot watch {}: {}",
                root.display(),
                std::io::Error::last_os_error()
            );
        }
    }
    n
}