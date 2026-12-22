//! Live index updates. A small root helper (`anything-watch`, started through pkexec)
//! watches the file systems with fanotify and reports *which directories* changed; the
//! app then re-reads just those, debounced. When the helper cannot resolve a batch — or
//! the kernel dropped events on queue overflow — it asks for a full rebuild, and the
//! periodic rescan corrects anything else it missed.

use crate::app::{apply_dirs, rescan_or_queue, Msg, Shared};
use async_channel::Sender;
use std::collections::HashSet;
use std::io::{ErrorKind, Read};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender as MpscSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Rebuild the index after this much quiet between file-system events…
const QUIET: Duration = Duration::from_secs(1);
/// …but never later than this after the first event of a burst.
const MAX_BURST: Duration = Duration::from_secs(5);
/// The accept loop polls this often (a non-blocking accept cannot be woken otherwise).
const ACCEPT_POLL: Duration = Duration::from_millis(100);
/// How often the monitor checks whether the helper exited on its own.
const MONITOR_POLL: Duration = Duration::from_millis(500);
/// Above this many distinct directories in one burst, re-reading them costs more than a
/// rebuild; the helper caps each batch at 1024, so this takes several batches of churn.
const MAX_DIRS: usize = 4096;

/// What one line of the helper's report means.
#[derive(Debug)]
enum WatchLine {
    /// `*` (or the legacy `e`): the helper could not resolve the batch — rebuild everything.
    Full,
    /// A directory whose contents changed, percent-decoded from the wire format.
    Dir(PathBuf),
}

/// The running helper: how to stop it, and the process itself.
pub struct Watcher {
    stop: Arc<AtomicBool>,
    child: Mutex<Child>,
}

/// True when the helper binary can be started (installed, or overridden for development).
pub fn helper_available() -> bool {
    helper_path().is_ok()
}

/// The helper binary: a development override, then the installed location.
fn helper_path() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("ANYTHING_WATCH") {
        return Ok(PathBuf::from(p));
    }
    let p = PathBuf::from("/usr/lib/anything/anything-watch");
    if p.exists() {
        Ok(p)
    } else {
        Err("the file system helper is not installed; install the .deb package for live updates".into())
    }
}

fn watch_socket_path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir).join("anything-watch.sock"),
        None => std::env::temp_dir().join(format!("anything-watch-{}.sock", unsafe { libc::getuid() })),
    }
}

/// Starts the root helper and the plumbing that turns its events into rescans.
/// The error is user-facing: it is shown when starting fails.
pub fn start(shared: &Arc<Shared>, tx: &Sender<Msg>) -> Result<(), String> {
    if shared.watcher.lock().unwrap().is_some() {
        return Ok(());
    }
    let (shared, tx) = (Arc::clone(shared), Sender::clone(tx));
    let helper = helper_path()?;
    let sock = watch_socket_path();
    std::fs::remove_file(&sock).ok();
    let listener =
        UnixListener::bind(&sock).map_err(|e| format!("cannot listen on {}: {e}", sock.display()))?;
    let (evt_tx, evt_rx) = mpsc::channel::<WatchLine>();
    let stop = Arc::new(AtomicBool::new(false));
    let (stop_accept, stop_debounce) = (stop.clone(), stop.clone());
    let (shared_d, tx_d) = (shared.clone(), tx.clone());
    std::thread::spawn(move || accept_loop(listener, evt_tx, stop_accept));
    std::thread::spawn(move || debounce_loop(evt_rx, shared_d, tx_d, stop_debounce));
    let mut cmd = std::process::Command::new("pkexec");
    cmd.arg(&helper).arg("--socket").arg(&sock);
    if std::env::var_os("ANYTHING_WATCH_DEBUG").is_some() {
        cmd.arg("--debug");
    }
    let child = cmd.spawn().map_err(|e| format!("cannot run pkexec: {e}"))?;
    let watcher = Arc::new(Watcher { stop: stop.clone(), child: Mutex::new(child) });
    *shared.watcher.lock().unwrap() = Some(watcher.clone());
    {
        let (shared, watcher) = (shared.clone(), watcher);
        std::thread::spawn(move || monitor_loop(shared, watcher));
    }
    Ok(())
}

/// Stops the helper (if running) and removes its socket. The reader and debounce threads
/// wind down on their own: the reader sees the socket close, the debounce thread the flag.
pub fn stop(shared: &Arc<Shared>) {
    let Some(watcher) = shared.watcher.lock().unwrap().take() else { return };
    watcher.stop.store(true, Ordering::SeqCst);
    if let Ok(mut child) = watcher.child.lock() {
        let _ = child.kill();
        let _ = child.wait();
    }
    std::fs::remove_file(watch_socket_path()).ok();
}

/// Forwards each complete line from the helper as one [`WatchLine`]. The helper writes
/// one percent-escaped path per changed directory per batch (or `*`); the debounce
/// thread coalesces from there.
fn accept_loop(listener: UnixListener, evt_tx: MpscSender<WatchLine>, stop: Arc<AtomicBool>) {
    listener.set_nonblocking(true).ok();
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((mut conn, _)) => {
                let (evt_tx, stop) = (evt_tx.clone(), stop.clone());
                std::thread::spawn(move || {
                    // Accumulate the stream, emit lines as they complete; `start` marks
                    // the first byte of the line being built, compacted after each read.
                    let mut acc: Vec<u8> = Vec::new();
                    let mut start = 0;
                    let mut chunk = [0u8; 8192];
                    while !stop.load(Ordering::SeqCst) {
                        match conn.read(&mut chunk) {
                            Ok(0) | Err(_) => return, // the helper went away
                            Ok(n) => {
                                acc.extend_from_slice(&chunk[..n]);
                                while let Some(rel) = acc[start..].iter().position(|&b| b == b'\n') {
                                    let end = start + rel;
                                    let line = &acc[start..end];
                                    start = end + 1;
                                    if let Some(wl) = parse_line(line)
                                        && evt_tx.send(wl).is_err()
                                    {
                                        return;
                                    }
                                }
                                if start > 0 {
                                    acc.drain(..start);
                                    start = 0;
                                }
                            }
                        }
                    }
                });
            }
            Err(ref e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(ACCEPT_POLL),
            Err(_) => return,
        }
    }
}

/// Decodes one wire-format line. `*` means the helper could not resolve the batch, `e`
/// is the pre-directory-FID protocol's tick; both mean "rebuild everything". Paths are
/// percent-escaped by the helper (`%25` → `%`, `%0A` → `\n`); empty lines are noise.
fn parse_line(line: &[u8]) -> Option<WatchLine> {
    match line {
        b"*" | b"e" => Some(WatchLine::Full),
        b"" => None,
        _ => Some(WatchLine::Dir(decode_path(line))),
    }
}

/// Reverses the helper's escaping. Only the two escapes it emits exist; anything else
/// (including a stray `%`) passes through untouched.
fn decode_path(escaped: &[u8]) -> PathBuf {
    let mut out = Vec::with_capacity(escaped.len());
    let mut i = 0;
    while i < escaped.len() {
        if escaped[i] == b'%' && escaped[i + 1..].starts_with(b"25") {
            out.push(b'%');
            i += 3;
        } else if escaped[i] == b'%' && escaped[i + 1..].starts_with(b"0A") {
            out.push(b'\n');
            i += 3;
        } else {
            out.push(escaped[i]);
            i += 1;
        }
    }
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

/// Collapses file-system activity into one update per burst: after QUIET of quiet, but no
/// later than MAX_BURST after the first event, so a continuous stream still updates. The
/// burst's directories are accumulated and deduplicated; `Full` — or more than MAX_DIRS
/// of them — degrades to a full rebuild.
fn debounce_loop(evt_rx: Receiver<WatchLine>, shared: Arc<Shared>, tx: Sender<Msg>, stop: Arc<AtomicBool>) {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut full = false;
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        match evt_rx.recv_timeout(QUIET) {
            Ok(wl) => collect_line(wl, &mut dirs, &mut seen, &mut full),
            Err(RecvTimeoutError::Timeout) => continue, // re-check the stop flag
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let deadline = Instant::now() + MAX_BURST;
        while Instant::now() < deadline {
            match evt_rx.recv_timeout(QUIET) {
                Ok(wl) => {
                    collect_line(wl, &mut dirs, &mut seen, &mut full);
                    if full || dirs.len() > MAX_DIRS {
                        break; // nothing more to accumulate
                    }
                }
                Err(RecvTimeoutError::Timeout) => break, // quiet: the burst is over
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if stop.load(Ordering::SeqCst) {
            return;
        }
        if full || dirs.len() > MAX_DIRS {
            dirs.clear();
            rescan_or_queue(&shared, &tx);
        } else if !dirs.is_empty() {
            let batch = std::mem::take(&mut dirs);
            apply_dirs(&shared, &tx, batch);
        }
        seen.clear();
    }
}

/// Files one reported line into the burst accumulator.
fn collect_line(wl: WatchLine, dirs: &mut Vec<PathBuf>, seen: &mut HashSet<PathBuf>, full: &mut bool) {
    match wl {
        WatchLine::Full => *full = true,
        WatchLine::Dir(p) => {
            if seen.insert(p.clone()) {
                dirs.push(p);
            }
        }
    }
}

/// The helper never exits while the app runs. If pkexec exits on its own — the password
/// prompt was declined, or the helper failed — turn the feature back off.
fn monitor_loop(shared: Arc<Shared>, watcher: Arc<Watcher>) {
    loop {
        std::thread::sleep(MONITOR_POLL);
        if watcher.stop.load(Ordering::SeqCst) {
            return; // stop() is cleaning up
        }
        let Some(status) = watcher.child.lock().unwrap().try_wait().ok().flatten() else { continue };
        if watcher.stop.load(Ordering::SeqCst) {
            return;
        }
        eprintln!("live updates helper exited ({status}); turning live updates off");
        {
            let mut s = shared.settings.lock().unwrap();
            s.live_updates = false;
            s.save();
        }
        shared.watcher.lock().unwrap().take();
        std::fs::remove_file(watch_socket_path()).ok();
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_and_legacy_ticks_are_full() {
        assert!(matches!(parse_line(b"*"), Some(WatchLine::Full)));
        assert!(matches!(parse_line(b"e"), Some(WatchLine::Full)));
    }

    #[test]
    fn empty_line_is_ignored() {
        assert!(parse_line(b"").is_none());
    }

    #[test]
    fn plain_path_decodes_to_itself() {
        match parse_line(b"/home/munna/docs") {
            Some(WatchLine::Dir(p)) => assert_eq!(p, PathBuf::from("/home/munna/docs")),
            other => panic!("expected a dir, got {other:?}"),
        }
    }

    #[test]
    fn percent_escapes_are_reversed() {
        // The helper writes '%' as %25 and '\n' as %0A; decoding must restore them.
        assert_eq!(decode_path(b"100%25done"), PathBuf::from("100%done"));
        assert_eq!(decode_path(b"two%0Alines"), PathBuf::from("two\nlines"));
        // A stray '%' that starts no known escape passes through untouched.
        assert_eq!(decode_path(b"a%b"), PathBuf::from("a%b"));
        assert_eq!(decode_path(b"end%"), PathBuf::from("end%"));
    }

    #[test]
    fn decode_matches_helper_escaping() {
        // Round-trip against the exact escapes the helper emits.
        let raw = "we%ird/path\nand more";
        let mut escaped = Vec::new();
        for &b in raw.as_bytes() {
            match b {
                b'%' => escaped.extend_from_slice(b"%25"),
                b'\n' => escaped.extend_from_slice(b"%0A"),
                _ => escaped.push(b),
            }
        }
        assert_eq!(decode_path(&escaped), PathBuf::from(raw));
    }

    #[test]
    fn collect_line_dedupes_and_flags_full() {
        let mut dirs = Vec::new();
        let mut seen = HashSet::new();
        let mut full = false;
        collect_line(WatchLine::Dir(PathBuf::from("/a")), &mut dirs, &mut seen, &mut full);
        collect_line(WatchLine::Dir(PathBuf::from("/a")), &mut dirs, &mut seen, &mut full); // dup
        collect_line(WatchLine::Dir(PathBuf::from("/b")), &mut dirs, &mut seen, &mut full);
        assert_eq!(dirs.len(), 2);
        assert!(!full);
        collect_line(WatchLine::Full, &mut dirs, &mut seen, &mut full);
        assert!(full);
    }
}
