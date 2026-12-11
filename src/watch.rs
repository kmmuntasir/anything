//! Live index updates. A small root helper (`anything-watch`, started through pkexec)
//! watches the file systems with fanotify and reports that *something* changed; the app
//! then rebuilds its index, debounced. The helper never resolves event paths: the payload
//! is irrelevant, the rebuild is exact, and the periodic rescan corrects anything the
//! kernel dropped on queue overflow.

use crate::app::{rescan_or_queue, Msg, Shared};
use async_channel::Sender;
use std::io::{ErrorKind, Read};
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
    let (evt_tx, evt_rx) = mpsc::channel::<()>();
    let stop = Arc::new(AtomicBool::new(false));
    let (stop_accept, stop_debounce) = (stop.clone(), stop.clone());
    let (shared_d, tx_d) = (shared.clone(), tx.clone());
    std::thread::spawn(move || accept_loop(listener, evt_tx, stop_accept));
    std::thread::spawn(move || debounce_loop(evt_rx, shared_d, tx_d, stop_debounce));
    let child = std::process::Command::new("pkexec")
        .arg(&helper)
        .arg("--socket")
        .arg(&sock)
        .spawn()
        .map_err(|e| format!("cannot run pkexec: {e}"))?;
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

/// Forwards each read from the helper as one "something changed" tick. The helper writes
/// one line per batch of kernel events; the debounce thread coalesces from there.
fn accept_loop(listener: UnixListener, evt_tx: MpscSender<()>, stop: Arc<AtomicBool>) {
    listener.set_nonblocking(true).ok();
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((mut conn, _)) => {
                let (evt_tx, stop) = (evt_tx.clone(), stop.clone());
                std::thread::spawn(move || {
                    let mut buf = [0u8; 256];
                    while !stop.load(Ordering::SeqCst) {
                        match conn.read(&mut buf) {
                            Ok(0) | Err(_) => return, // the helper went away
                            Ok(_) => {
                                if evt_tx.send(()).is_err() {
                                    return;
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

/// Collapses file-system activity into one rescan per burst: after QUIET of quiet, but no
/// later than MAX_BURST after the first event, so a continuous stream still rebuilds.
fn debounce_loop(evt_rx: Receiver<()>, shared: Arc<Shared>, tx: Sender<Msg>, stop: Arc<AtomicBool>) {
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        match evt_rx.recv_timeout(QUIET) {
            Ok(()) => {}
            Err(RecvTimeoutError::Timeout) => continue, // re-check the stop flag
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let deadline = Instant::now() + MAX_BURST;
        while Instant::now() < deadline {
            match evt_rx.recv_timeout(QUIET) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => break, // quiet: the burst is over
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if stop.load(Ordering::SeqCst) {
            return;
        }
        rescan_or_queue(&shared, &tx);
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