//! anything-watch: the root half of live updates.
//!
//! Watches every indexed file system with fanotify and tells the Anything app *which*
//! directories changed, so the app can re-read only those (and fall back to a full
//! rescan when it cannot tell). Started by the app through pkexec:
//! `anything-watch --socket <path> [--debug]`. Exits when the app goes away (its socket
//! closes or its writes fail) or when its parent (pkexec) is killed. Never writes to the
//! file system, never spawns anything.
//!
//! # Wire protocol (v2)
//!
//! Per batch of fanotify events, zero or more lines:
//!
//! - `<path>\n` — the directory at `<path>` changed. Paths are percent-escaped because
//!   directory names may contain newlines: `%` -> `%25`, newline -> `%0A`.
//! - `*\n` — a full rescan is needed: the event queue overflowed, the batch held too many
//!   distinct directories, the buffer could not be parsed, or the kernel has no
//!   FAN_REPORT_DIR_FID (legacy mode reproduces the old "rescan on any event" behaviour).
//!
//! Batches where nothing could be resolved produce no line at all; the app's periodic
//! rescan is the backstop for those.
//!
//! # Event format (verified against Linux 7.0 source: fs/notify/fanotify/*,
//! # include/uapi/linux/fanotify.h)
//!
//! The group is opened `FAN_CLASS_NOTIF | FAN_REPORT_FID | FAN_REPORT_DIR_FID` (no
//! FAN_REPORT_NAME, no FAN_REPORT_TARGET_FID). With those flags every directory-entry
//! event carries a single `FAN_EVENT_INFO_TYPE_DFID` info record with the file handle of
//! the *affected directory* — the parent for create/delete/move events, the directory
//! itself for delete-self/move-self. A rename produces MOVED_FROM (old parent) and
//! MOVED_TO (new parent), so both sides are covered without FAN_RENAME.
//!
//! Each info record is: hdr{info_type u8, pad u8, len u16} + fsid[2×s32] +
//! handle_bytes u32 + handle_type u32 + f_handle[handle_bytes] (+ optional NUL name for
//! the `_DFID_NAME` types), zero-padded to 4 bytes. The record's `fsid` equals the
//! mount's statfs `f_fsid`, which pins a handle to its file system.
//!
//! File systems that cannot encode file handles cannot be marked at all (the kernel
//! rejects zero-fsid file systems like fuse, and file systems without exportfs support),
//! so marked file systems always produce resolvable handles — except for rare transient
//! encode failures, which arrive as records with `handle_bytes = 0` / `FILEID_INVALID`
//! and are dropped here (the app's periodic rescan covers them).

use anything::index::mounts;
use std::collections::HashSet;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Events that change what the index contains. Content writes (FAN_MODIFY) and attribute
/// changes do not: the index stores names only, and size/date are read lazily.
const WATCH_MASK: u64 =
    libc::FAN_CREATE | libc::FAN_DELETE | libc::FAN_MOVE | libc::FAN_DELETE_SELF | libc::FAN_MOVE_SELF;

/// Mark newly mounted file systems this often; the poll loop wakes every 5 s anyway.
const REFRESH: Duration = Duration::from_secs(60);

/// Sent to the app when a full rescan is needed (see module docs).
const FULL: &[u8] = b"*\n";

// --- fanotify event format (see module docs) ---

/// `fanotify_event_metadata` is 24 bytes; info records span [metadata_len, event_len).
const META_LEN: usize = 24;
/// The kernel stamps `fanotify_event_metadata.vers` with this (3). A different value means
/// the metadata layout may have changed: fail safe (full rescan) rather than misparse.
const FANOTIFY_VERSION: u8 = libc::FANOTIFY_METADATA_VERSION;
const FAN_Q_OVERFLOW: u64 = 0x0000_4000;
/// Info-record types (include/uapi/linux/fanotify.h). Only the DFID family carries a
/// directory handle; FAN_EVENT_INFO_TYPE_FID (1) is the object's own handle and is
/// ignored. PIDFD/ERROR/RANGE/MNT (4..7) cannot occur in this group; an unexpected
/// record is a parse anomaly and asks for a full rescan.
const INFO_TYPE_DFID_NAME: u8 = 2;
const INFO_TYPE_DFID: u8 = 3;
const INFO_TYPE_OLD_DFID_NAME: u8 = 10;
const INFO_TYPE_NEW_DFID_NAME: u8 = 12;
/// Fixed part of an info record: hdr(4) + fsid(8) + handle_bytes(4) + handle_type(4).
const INFO_FIXED: usize = 20;
/// The kernel mangles unencodable handles with type FILEID_INVALID and no bytes.
const FILEID_INVALID: u32 = 0xff;
const MAX_HANDLE_SZ: usize = 128;
/// More distinct directories than this in one batch would cost about as much to
/// re-read as a full rescan — ask for one instead.
const MAX_DIRS: usize = 1024;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let debug = args.iter().any(|a| a == "--debug");
    let socket = args
        .iter()
        .position(|a| a == "--socket")
        .and_then(|i| args.get(i + 1).cloned());
    let Some(socket) = socket else {
        eprintln!("usage: anything-watch --socket <path> [--debug]");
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
    // Roots that failed to mark, warned about once. Retrying stays silent so a mount
    // that later becomes watchable (e.g. an autofs trigger) is still picked up.
    let mut warned = HashSet::new();
    let mut mount_fds: Vec<MountFd> = Vec::new();
    let mut fid_mode = false;
    // Probe with a non-FID group first; verbose=false so expected failures stay quiet.
    let mut n = mark_mounts(fd, &roots, &mut marked, &mut warned, false).len();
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
        fid_mode = true;
        n = mark_mounts(fd, &roots, &mut marked, &mut warned, true).len();
        // Keep an open fd + fsid per marked root so event handles can be resolved
        // with open_by_handle_at (see module docs).
        if fid_mode {
            for root in &marked {
                if let Some(m) = open_mount_fd(root) {
                    mount_fds.push(m);
                }
            }
        }
    }
    if n == 0 {
        eprintln!("could not mark any file system for fanotify; giving up");
        std::process::exit(1);
    }
    if debug {
        eprintln!(
            "anything-watch: fid_mode={fid_mode}, marked {} root(s): {marked:?}",
            marked.len()
        );
        for m in &mount_fds {
            eprintln!(
                "anything-watch:   mount fd {} root={:?} fsid={:02x?}",
                m.fd, m.root, m.fsid
            );
        }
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
            // Read the whole batch; one round of output per batch, the app debounces.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                let out = if fid_mode {
                    batch_lines(&buf[..n as usize], &mount_fds, debug)
                } else {
                    // Legacy kernel without FAN_REPORT_DIR_FID: we cannot tell which
                    // directory changed, so ask for a full rescan (the old behaviour).
                    FULL.to_vec()
                };
                if !out.is_empty() && conn.write_all(&out).is_err() {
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
            let (current, _) = mounts();
            let before = marked.len();
            mark_mounts(fd, &current, &mut marked, &mut warned, true);
            if fid_mode {
                for root in &marked[before..] {
                    if let Some(m) = open_mount_fd(root) {
                        mount_fds.push(m);
                    }
                }
            }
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

/// Marks every root not marked yet; returns the roots newly marked. A mount that
/// refuses marks (file systems without file-handle support, some network file systems)
/// is skipped — with `verbose`, a warning — the periodic rescan still covers it.
fn mark_mounts(
    fd: libc::c_int,
    roots: &[PathBuf],
    marked: &mut Vec<PathBuf>,
    warned: &mut HashSet<PathBuf>,
    verbose: bool,
) -> Vec<PathBuf> {
    let mut newly = Vec::new();
    for root in roots {
        if marked.iter().any(|m| m == root) {
            continue;
        }
        // File names are bytes; a NUL cannot occur in a Linux path, but be safe.
        let Ok(path) = std::ffi::CString::new(root.as_os_str().as_bytes()) else {
            continue;
        };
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
            newly.push(root.clone());
        } else if verbose && !warned.contains(root) {
            eprintln!(
                "cannot watch {}: {}",
                root.display(),
                std::io::Error::last_os_error()
            );
            warned.insert(root.clone());
        }
    }
    newly
}

/// Turns one parsed batch into protocol-v2 output lines (see module docs).
fn batch_lines(buf: &[u8], mount_fds: &[MountFd], debug: bool) -> Vec<u8> {
    let handles = match parse_batch(buf) {
        Parsed::Full => {
            if debug {
                eprintln!("anything-watch: batch of {} bytes needs a full rescan", buf.len());
            }
            return FULL.to_vec();
        }
        Parsed::Handles(h) => h,
    };
    let mut out = Vec::new();
    let mut unresolved = 0;
    for h in &handles {
        match resolve_handle(h, mount_fds, debug) {
            Some(path) => {
                escape_path(&path, &mut out);
                out.push(b'\n');
            }
            None => unresolved += 1,
        }
    }
    if debug {
        eprintln!(
            "anything-watch: batch: {} unique dirs, {} resolved, {} unresolved",
            handles.len(),
            handles.len().saturating_sub(unresolved),
            unresolved
        );
    }
    out
}

/// One changed-directory file handle extracted from an event batch.
#[derive(Clone, PartialEq, Eq, Hash)]
struct DirHandle {
    /// File-system id from the record; equals the mount's statfs f_fsid.
    fsid: [u8; 8],
    handle_type: u32,
    f_handle: Vec<u8>,
}

/// Result of parsing one `read()` batch of fanotify events.
enum Parsed {
    /// Full rescan needed: overflow, too many distinct directories, or a malformed
    /// buffer (a bug here or a kernel change must fail safe, not silently stale).
    Full,
    /// Unique changed-directory handles. Unresolvable ones are included; the caller
    /// resolves them and drops failures. May be empty (e.g. bare-metadata events from
    /// a file system whose handles could not be encoded).
    Handles(Vec<DirHandle>),
}

/// Reads a native-endian integer from `buf[off..off + n]`. Every call site has
/// bounds-checked `off + n` first; the `try_into` on an exactly-sized slice cannot fail.
fn u16_at(buf: &[u8], off: usize) -> u16 {
    u16::from_ne_bytes(buf[off..off + 2].try_into().expect("2 bytes"))
}
fn u32_at(buf: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes(buf[off..off + 4].try_into().expect("4 bytes"))
}
fn u64_at(buf: &[u8], off: usize) -> u64 {
    u64::from_ne_bytes(buf[off..off + 8].try_into().expect("8 bytes"))
}

/// Parses one read() batch: walks events by `event_len`, extracts the directory handle
/// from every DFID-family info record, dedupes by (fsid, handle_type, handle bytes).
///
/// Defensive by design: every offset and length is bounds-checked, and any anomaly maps
/// to `Parsed::Full` — the pre-incremental behaviour, which is always safe.
fn parse_batch(buf: &[u8]) -> Parsed {
    let mut out: Vec<DirHandle> = Vec::new();
    let mut seen: HashSet<(&[u8; 8], u32, &[u8])> = HashSet::new();
    let mut off = 0usize;
    while off < buf.len() {
        // --- event metadata ---
        if buf.len() - off < META_LEN {
            return Parsed::Full; // truncated metadata
        }
        let event_len = u32_at(buf, off) as usize;
        let vers = buf[off + 4];
        let metadata_len = u16_at(buf, off + 6) as usize;
        let mask = u64_at(buf, off + 8);
        if vers != FANOTIFY_VERSION
            || metadata_len < META_LEN
            || metadata_len > event_len
            || event_len < META_LEN
            || off + event_len > buf.len()
        {
            return Parsed::Full;
        }
        if mask & FAN_Q_OVERFLOW != 0 {
            return Parsed::Full; // events were lost; only a full rescan is trustworthy
        }
        // --- info records: [off + metadata_len, off + event_len) ---
        let mut r = off + metadata_len;
        let end = off + event_len;
        while r < end {
            if end - r < 4 {
                return Parsed::Full;
            }
            let info_type = buf[r];
            let rec_len = u16_at(buf, r + 2) as usize;
            // Every FID-family record is at least the fixed header; the kernel
            // 4-byte-aligns every record.
            if rec_len < INFO_FIXED || rec_len % 4 != 0 || r + rec_len > end {
                return Parsed::Full;
            }
            let is_dir_rec = matches!(
                info_type,
                INFO_TYPE_DFID
                    | INFO_TYPE_DFID_NAME
                    | INFO_TYPE_OLD_DFID_NAME
                    | INFO_TYPE_NEW_DFID_NAME
            );
            if is_dir_rec {
                let fsid: &[u8; 8] = buf[r + 4..r + 12].try_into().expect("slice is 8 bytes");
                let handle_bytes = u32_at(buf, r + 12) as usize;
                let handle_type = u32_at(buf, r + 16);
                // A handle larger than MAX_HANDLE_SZ, or one running past the record,
                // cannot come from this kernel: treat as corruption and ask for a full
                // rescan rather than silently dropping.
                if handle_bytes > MAX_HANDLE_SZ
                    || (handle_bytes > 0 && r + INFO_FIXED + handle_bytes > end)
                {
                    return Parsed::Full;
                }
                // The kernel emits handle_bytes = 0 / FILEID_INVALID when it could not
                // encode a handle; such an event cannot be attributed to a directory and
                // is dropped (the app's periodic rescan is the backstop).
                if handle_bytes > 0 && handle_type != 0 && handle_type != FILEID_INVALID {
                    let fh = &buf[r + INFO_FIXED..r + INFO_FIXED + handle_bytes];
                    if seen.insert((fsid, handle_type, fh)) {
                        out.push(DirHandle {
                            fsid: *fsid,
                            handle_type,
                            f_handle: fh.to_vec(),
                        });
                        if out.len() > MAX_DIRS {
                            return Parsed::Full;
                        }
                    }
                }
            }
            // FID records (the object's own handle) and any future record type are
            // skipped by length.
            r += rec_len;
        }
        off += event_len;
    }
    Parsed::Handles(out)
}

/// Appends `path` to `out`, percent-escaping the two bytes that would break the line
/// protocol. The app decodes with the exact inverse (`%25` -> `%`, `%0A` -> newline).
fn escape_path(path: &Path, out: &mut Vec<u8>) {
    for &b in path.as_os_str().as_bytes() {
        match b {
            b'%' => out.extend_from_slice(b"%25"),
            b'\n' => out.extend_from_slice(b"%0A"),
            _ => out.push(b),
        }
    }
}

/// True when `path` is `root` itself or lives underneath it. Component-wise, so
/// `/home/munna` does not match `/home/munna2`.
fn under_root(path: &Path, root: &Path) -> bool {
    path == root || path.starts_with(root)
}

/// A marked root with an open fd usable as the `mount_fd` argument of
/// `open_by_handle_at`, plus the file-system id statfs reports for it — the same id
/// fanotify puts in every record from that file system.
struct MountFd {
    root: PathBuf,
    fd: RawFd,
    fsid: [u8; 8],
}

/// Opens `root` for handle resolution and records its fsid. Not O_PATH: open_by_handle_at
/// takes its mount fd through fdget(), which rejects O_PATH files with EBADF (measured on
/// 7.0). statfs f_fsid is the id the kernel caches at mark time and reports in events.
fn open_mount_fd(root: &Path) -> Option<MountFd> {
    let c_root = std::ffi::CString::new(root.as_os_str().as_bytes()).ok()?;
    let fd = unsafe { libc::open(c_root.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c_root.as_ptr(), &mut st) } != 0 {
        unsafe { libc::close(fd) };
        return None;
    }
    // f_fsid is glibc's __fsid_t { int val[2] } — the same 8 bytes the kernel copies
    // into the fanotify record's fsid. Read them as raw bytes so the exact libc type
    // layout does not matter.
    debug_assert_eq!(std::mem::size_of::<libc::fsid_t>(), 8);
    let mut fsid = [0u8; 8];
    unsafe {
        std::ptr::copy_nonoverlapping(
            &st.f_fsid as *const libc::fsid_t as *const u8,
            fsid.as_mut_ptr(),
            8,
        );
    }
    Some(MountFd {
        root: root.to_path_buf(),
        fd,
        fsid,
    })
}

/// Resolves one directory handle to an absolute path under one of the watched roots,
/// or None when no watched file system can open it (deleted directory, transient encode
/// failure, unmounted file system, ...).
fn resolve_handle(h: &DirHandle, mount_fds: &[MountFd], debug: bool) -> Option<PathBuf> {
    // The record's fsid pins the handle to its file system; prefer that mount's fd,
    // then try the rest (a missing fsid-map entry must not lose the event).
    let mut fds: Vec<RawFd> = mount_fds
        .iter()
        .filter(|m| m.fsid == h.fsid)
        .map(|m| m.fd)
        .collect();
    fds.extend(
        mount_fds
            .iter()
            .filter(|m| m.fsid != h.fsid)
            .map(|m| m.fd),
    );
    // struct file_handle wire form: handle_bytes u32, handle_type i32, f_handle[].
    let mut wire = Vec::with_capacity(8 + h.f_handle.len());
    wire.extend_from_slice(&(h.f_handle.len() as u32).to_ne_bytes());
    wire.extend_from_slice(&h.handle_type.to_ne_bytes());
    wire.extend_from_slice(&h.f_handle);
    for &mfd in &fds {
        let fd = unsafe {
            libc::open_by_handle_at(
                mfd,
                wire.as_ptr() as *mut libc::file_handle,
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            if debug {
                eprintln!(
                    "anything-watch:   open_by_handle_at(mfd={mfd}) -> {}",
                    std::io::Error::last_os_error()
                );
            }
            continue;
        }
        let path = read_fd_path(fd);
        unsafe { libc::close(fd) };
        if let Some(path) = path {
            // Misresolution guard: only paths under a watched root are meaningful to
            // the index (a handle decoded against the wrong file system, or a bind-mount
            // oddity, lands elsewhere — dropping it is safe, the periodic rescan covers).
            if mount_fds.iter().any(|m| under_root(&path, &m.root)) {
                return Some(path);
            }
            if debug {
                eprintln!("anything-watch:   {path:?} not under a watched root; dropping");
            }
        }
    }
    None
}

/// The path an open file descriptor refers to, via /proc.
fn read_fd_path(fd: RawFd) -> Option<PathBuf> {
    let link = std::ffi::CString::new(format!("/proc/self/fd/{fd}")).ok()?;
    let mut buf = [0u8; 4096]; // PATH_MAX
    let n = unsafe { libc::readlink(link.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    if n <= 0 {
        return None;
    }
    Some(PathBuf::from(std::ffi::OsString::from_vec(
        buf[..n as usize].to_vec(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- synthetic event builders (mirror the verified kernel wire format) ---

    fn metadata(event_len: u32, mask: u64) -> Vec<u8> {
        let mut m = Vec::with_capacity(META_LEN);
        m.extend_from_slice(&event_len.to_ne_bytes());
        m.push(FANOTIFY_VERSION); // vers
        m.push(0); // reserved
        m.extend_from_slice(&(META_LEN as u16).to_ne_bytes()); // metadata_len
        m.extend_from_slice(&mask.to_ne_bytes());
        m.extend_from_slice(&(-1i32).to_ne_bytes()); // fd = FAN_NOFD in FID mode
        m.extend_from_slice(&0i32.to_ne_bytes()); // pid
        assert_eq!(m.len(), META_LEN);
        m
    }

    /// One info record. `name` (with its NUL) is appended for the _DFID_NAME types,
    /// exactly as the kernel does.
    fn record(info_type: u8, fsid: [u8; 8], handle_type: u32, f_handle: &[u8], name: &[u8]) -> Vec<u8> {
        let mut r = Vec::new();
        r.push(info_type);
        r.push(0); // pad
        let body = INFO_FIXED + f_handle.len() + if name.is_empty() { 0 } else { name.len() + 1 };
        let len = (body + 3) & !3;
        r.extend_from_slice(&(len as u16).to_ne_bytes());
        r.extend_from_slice(&fsid);
        r.extend_from_slice(&(f_handle.len() as u32).to_ne_bytes());
        r.extend_from_slice(&handle_type.to_ne_bytes());
        r.extend_from_slice(f_handle);
        if !name.is_empty() {
            r.extend_from_slice(name);
            r.push(0);
        }
        while r.len() % 4 != 0 {
            r.push(0);
        }
        assert_eq!(r.len(), len as usize);
        r
    }

    fn dfid(fsid: [u8; 8], handle_type: u32, f_handle: &[u8]) -> Vec<u8> {
        record(INFO_TYPE_DFID, fsid, handle_type, f_handle, &[])
    }

    fn event(mask: u64, records: &[Vec<u8>]) -> Vec<u8> {
        let total: u32 = 24 + records.iter().map(|r| r.len() as u32).sum::<u32>();
        let mut e = metadata(total, mask);
        for r in records {
            e.extend_from_slice(r);
        }
        e
    }

    const FSID_A: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    const FSID_B: [u8; 8] = [8, 7, 6, 5, 4, 3, 2, 1];
    const H_DIR: u32 = 1; // FILEID_INO32_GEN
    const F_A: &[u8] = &[0xaa, 0xbb, 0xcc, 0xdd, 0x11, 0x22, 0x33, 0x44];
    const F_B: &[u8] = &[0x99, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22];

    fn handles_of(buf: &[u8]) -> Vec<DirHandle> {
        match parse_batch(buf) {
            Parsed::Full => panic!("expected Handles, got Full"),
            Parsed::Handles(h) => h,
        }
    }

    #[test]
    fn single_create_event_yields_parent_dir() {
        // The canonical case: FAN_CREATE on a watched dir, one DFID record.
        let buf = event(libc::FAN_CREATE, &[dfid(FSID_A, H_DIR, F_A)]);
        let h = handles_of(&buf);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].fsid, FSID_A);
        assert_eq!(h[0].handle_type, H_DIR);
        assert_eq!(h[0].f_handle, F_A);
    }

    #[test]
    fn dedupes_same_dir_across_events() {
        // A burst hitting the same directory, plus one other directory.
        let mut buf = event(libc::FAN_CREATE, &[dfid(FSID_A, H_DIR, F_A)]);
        buf.extend(event(libc::FAN_DELETE, &[dfid(FSID_A, H_DIR, F_A)]));
        buf.extend(event(libc::FAN_MOVE | libc::FAN_MOVED_TO, &[dfid(FSID_B, H_DIR, F_B)]));
        let h = handles_of(&buf);
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].f_handle, F_A);
        assert_eq!(h[1].f_handle, F_B);
    }

    #[test]
    fn same_handle_on_different_fs_is_not_deduped() {
        let mut buf = event(libc::FAN_CREATE, &[dfid(FSID_A, H_DIR, F_A)]);
        buf.extend(event(libc::FAN_CREATE, &[dfid(FSID_B, H_DIR, F_A)]));
        assert_eq!(handles_of(&buf).len(), 2);
    }

    #[test]
    fn overflow_asks_full_rescan() {
        let buf = event(libc::FAN_Q_OVERFLOW, &[]);
        assert!(matches!(parse_batch(&buf), Parsed::Full));
    }

    #[test]
    fn bare_metadata_event_is_dropped_not_full() {
        // File systems whose handles could not be encoded send bare 24-byte events;
        // they must not trigger a full rescan (that is the freeze we are fixing).
        let buf = metadata(24, libc::FAN_CREATE);
        assert!(matches!(parse_batch(&buf), Parsed::Handles(h) if h.is_empty()));
    }

    #[test]
    fn fid_record_is_ignored() {
        // A file MOVE_SELF reports the object's own handle (FID type) — not a directory.
        let fid_rec = record(1, FSID_A, H_DIR, F_A, &[]);
        let buf = event(libc::FAN_MOVE_SELF, &[fid_rec]);
        assert!(matches!(parse_batch(&buf), Parsed::Handles(h) if h.is_empty()));
    }

    #[test]
    fn dfid_name_record_yields_handle_and_skips_name() {
        let rec = record(INFO_TYPE_DFID_NAME, FSID_A, H_DIR, F_A, b"sub dir\nname");
        let buf = event(libc::FAN_CREATE, &[rec]);
        let h = handles_of(&buf);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].f_handle, F_A);
    }

    #[test]
    fn rename_pair_yields_both_parents() {
        // OLD_DFID_NAME (source dir) + NEW_DFID_NAME (target dir) in one event.
        let old = record(INFO_TYPE_OLD_DFID_NAME, FSID_A, H_DIR, F_A, b"old");
        let new = record(INFO_TYPE_NEW_DFID_NAME, FSID_A, H_DIR, F_B, b"new");
        let buf = event(libc::FAN_RENAME, &[old, new]);
        let h = handles_of(&buf);
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].f_handle, F_A);
        assert_eq!(h[1].f_handle, F_B);
    }

    #[test]
    fn dfid_plus_fid_in_one_event() {
        // Kernel variants may stack a DFID (dir) and a FID (object) record; only the
        // DFID one counts.
        let d = dfid(FSID_A, H_DIR, F_A);
        let f = record(1, FSID_A, H_DIR, F_B, &[]);
        let buf = event(libc::FAN_CREATE, &[d, f]);
        let h = handles_of(&buf);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].f_handle, F_A);
    }

    #[test]
    fn invalid_handles_are_dropped() {
        // handle_bytes = 0 and FILEID_INVALID: kernel could not encode — drop quietly.
        let zero = dfid(FSID_A, H_DIR, &[]);
        let invalid = record(INFO_TYPE_DFID, FSID_A, FILEID_INVALID, F_A, &[]);
        let buf = event(libc::FAN_CREATE, &[zero, invalid]);
        assert!(matches!(parse_batch(&buf), Parsed::Handles(h) if h.is_empty()));
    }

    #[test]
    fn oversized_handle_is_an_anomaly() {
        // handle_bytes > MAX_HANDLE_SZ cannot come from this kernel; fail safe.
        let mut rec = dfid(FSID_A, H_DIR, F_A);
        rec[12..16].copy_from_slice(&((MAX_HANDLE_SZ as u32) + 1).to_ne_bytes());
        let buf = event(libc::FAN_CREATE, &[rec]);
        assert!(matches!(parse_batch(&buf), Parsed::Full));
    }

    #[test]
    fn truncated_event_is_full() {
        let mut buf = event(libc::FAN_CREATE, &[dfid(FSID_A, H_DIR, F_A)]);
        buf.truncate(buf.len() - 3); // event_len now overruns the buffer
        assert!(matches!(parse_batch(&buf), Parsed::Full));
    }

    #[test]
    fn truncated_metadata_is_full() {
        let buf = event(libc::FAN_CREATE, &[dfid(FSID_A, H_DIR, F_A)]);
        assert!(matches!(parse_batch(&buf[..10]), Parsed::Full));
    }

    #[test]
    fn bad_record_len_is_full() {
        // Not 4-byte aligned.
        let mut rec = dfid(FSID_A, H_DIR, F_A);
        rec[2..4].copy_from_slice(&22u16.to_ne_bytes());
        let buf = event(libc::FAN_CREATE, &[rec]);
        assert!(matches!(parse_batch(&buf), Parsed::Full));
        // Too small for the fixed header (e.g. a PIDFD record, which cannot occur here).
        let mut rec = dfid(FSID_A, H_DIR, F_A);
        rec[2..4].copy_from_slice(&8u16.to_ne_bytes());
        let buf = event(libc::FAN_CREATE, &[rec]);
        assert!(matches!(parse_batch(&buf), Parsed::Full));
    }

    #[test]
    fn version_mismatch_is_full() {
        let mut buf = event(libc::FAN_CREATE, &[dfid(FSID_A, H_DIR, F_A)]);
        buf[4] = 2; // vers
        assert!(matches!(parse_batch(&buf), Parsed::Full));
    }

    #[test]
    fn metadata_len_beyond_event_len_is_full() {
        let mut buf = event(libc::FAN_CREATE, &[dfid(FSID_A, H_DIR, F_A)]);
        buf[6..8].copy_from_slice(&999u16.to_ne_bytes());
        assert!(matches!(parse_batch(&buf), Parsed::Full));
    }

    #[test]
    fn too_many_distinct_dirs_is_full() {
        let mut buf = Vec::new();
        for i in 0..=(MAX_DIRS as u32) {
            let fh = i.to_ne_bytes(); // distinct handles
            buf.extend(event(libc::FAN_CREATE, &[dfid(FSID_A, H_DIR, &fh)]));
        }
        assert!(matches!(parse_batch(&buf), Parsed::Full));
    }

    #[test]
    fn empty_buffer_yields_nothing() {
        assert!(matches!(parse_batch(&[]), Parsed::Handles(h) if h.is_empty()));
    }

    #[test]
    fn escape_and_decode_round_trip() {
        // The app-side decoder (watch.rs, M3) must be the exact inverse of escape_path:
        // "%25" -> '%', "%0A" -> newline, anything else passes through.
        fn decode(escaped: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            let mut i = 0;
            while i < escaped.len() {
                if escaped[i] == b'%' && escaped[i + 1..].starts_with(b"25") {
                    out.push(b'%');
                    i += 3;
                    continue;
                }
                if escaped[i] == b'%' && escaped[i + 1..].starts_with(b"0A") {
                    out.push(b'\n');
                    i += 3;
                    continue;
                }
                out.push(escaped[i]);
                i += 1;
            }
            out
        }
        let path = PathBuf::from("/home/munna/na\nme%100");
        let mut esc = Vec::new();
        escape_path(&path, &mut esc);
        assert_eq!(esc, b"/home/munna/na%0Ame%25100");
        assert_eq!(decode(&esc), path.as_os_str().as_bytes());
        // A literal "%25" in a name survives: escaped to "%2525", decodes back.
        let path2 = PathBuf::from("/a%25b");
        let mut esc2 = Vec::new();
        escape_path(&path2, &mut esc2);
        assert_eq!(esc2, b"/a%2525b");
        assert_eq!(decode(&esc2), path2.as_os_str().as_bytes());
    }

    #[test]
    fn under_root_is_component_wise() {
        assert!(under_root(Path::new("/home/munna/x"), Path::new("/home/munna")));
        assert!(under_root(Path::new("/home/munna"), Path::new("/home/munna")));
        assert!(!under_root(Path::new("/home/munna2/x"), Path::new("/home/munna")));
        assert!(under_root(Path::new("/anything"), Path::new("/")));
    }
}