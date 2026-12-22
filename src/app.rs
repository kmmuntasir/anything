//! App state shared by the tray, the window and the watcher: the index cache, the
//! message channel and the rescan machinery.

use crate::index::{self, Index, UpdateCtx};
use crate::settings;
use crate::watch;
use async_channel::Sender;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// App ID for the portal and the Wayland app_id; matches the installed .desktop file name.
pub const APP_ID: &str = "io.github.kmmuntasir.Anything";
pub const APP_NAME: &str = "Anything";

/// Rescan when the window is shown and the index is older than this.
pub const STALE_AFTER: Duration = Duration::from_secs(120);

/// Rebuild the index this often while the app runs, so it stays fresh even while the window
/// stays closed and a window left open picks up new files.
pub const RESCAN_INTERVAL: Duration = Duration::from_secs(600);

#[derive(Clone, Debug)]
pub enum Msg {
    /// Show or hide the window. Carries an XDG activation token when the trigger provided one.
    Toggle(Option<String>),
    Rescan,
    Quit,
    IndexReady,
    /// A network-folder mount finished; carries the error message, if any.
    NetDone(Option<String>),
}

#[derive(Default)]
pub struct Shared {
    pub settings: Mutex<settings::Settings>,
    /// The global shortcut as the desktop reports it, e.g. "Ctrl+Alt+space".
    pub hotkey_desc: Mutex<String>,
    pub index: Mutex<Arc<Index>>,
    /// 0 = idle; otherwise the id of the newest scan, running or abandoned. See start_rescan.
    pub scan_gen: AtomicU64,
    /// The highest generation that finished; a scan is active while gen != done.
    pub scan_done: AtomicU64,
    /// When the newest scan started, for the stuck-scan check.
    pub scan_started: Mutex<Option<Instant>>,
    /// Set when a rescan was asked for while one was running; the finishing scan picks it up.
    pub rescan_pending: AtomicBool,
    /// While a full scan runs: the directories live updates changed meanwhile. The scan
    /// may have walked them before the change, so they are replayed on its result at the
    /// swap. None while no scan runs.
    pub scan_dirs: Mutex<Option<HashSet<PathBuf>>>,
    pub last_scan: Mutex<Option<Instant>>,
    /// The root file-system watcher, while it runs (see [`crate::watch`]).
    pub watcher: Mutex<Option<Arc<watch::Watcher>>>,
    /// Set when the app starts without a settings file: the first window asks about live
    /// updates once, before the helper is allowed to start.
    pub first_run: AtomicBool,
}

pub fn cache_path() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"))
        .join("anything/index.bin")
}

/// A scan stuck on an unresponsive mount (a stale NFS/CIFS server blocks read_dir in
/// uninterruptible sleep forever) must not block every future rescan: after this long the
/// scan is abandoned and the next one starts fresh. Its late result is discarded by the
/// generation check; one blocked thread per abandoned scan is leaked, which is the price
/// of keeping the app responsive.
pub const SCAN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Rebuilds the index on a background thread unless a scan is already running.
/// Returns false when the scan was skipped because one is active.
pub fn start_rescan(shared: &Arc<Shared>, tx: &Sender<Msg>) -> bool {
    // A scan is active until its generation is done; a stuck one is abandoned instead of
    // waited on forever.
    let active = shared.scan_gen.load(Ordering::SeqCst) != shared.scan_done.load(Ordering::SeqCst);
    if active
        && !shared
            .scan_started
            .lock()
            .unwrap()
            .is_some_and(|t| t.elapsed() > SCAN_TIMEOUT)
    {
        return false;
    }
    let scan_id = shared.scan_gen.fetch_add(1, Ordering::SeqCst) + 1;
    *shared.scan_started.lock().unwrap() = Some(Instant::now());
    *shared.scan_dirs.lock().unwrap() = Some(HashSet::new());
    let (shared, tx) = (shared.clone(), tx.clone());
    let (excludes, net) = {
        let s = shared.settings.lock().unwrap();
        (
            s.excludes.clone(),
            s.network
                .iter()
                .filter(|(_, p)| !p.is_empty())
                .map(|(_, p)| PathBuf::from(p))
                .collect::<Vec<_>>(),
        )
    };
    std::thread::spawn(move || {
        let t = Instant::now();
        // Own pool, so searches on the global rayon pool never wait behind blocked directory reads.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().expect("thread pool");
        let idx = pool.install(|| index::scan(&excludes, &net));
        eprintln!("indexed {} objects in {:.1?}", idx.len(), t.elapsed());
        if let Err(e) = idx.save(&cache_path()) {
            eprintln!("could not save index cache: {e}");
        }
        // Monotonic: a late result from an abandoned scan must not un-done a newer one.
        shared.scan_done.fetch_max(scan_id, Ordering::SeqCst);
        // Only the newest generation's result is applied; an abandoned scan's is dropped.
        // The swap and taking the replay set share the scan_dirs lock, the lock apply_dirs
        // records under: an update lands either in the set or on the new index.
        let replay = {
            let mut q = shared.scan_dirs.lock().unwrap();
            (shared.scan_gen.load(Ordering::SeqCst) == scan_id).then(|| {
                *shared.index.lock().unwrap() = Arc::new(idx);
                q.take().unwrap_or_default()
            })
        };
        if let Some(replay) = replay {
            *shared.last_scan.lock().unwrap() = Some(Instant::now());
            tx.send_blocking(Msg::IndexReady).ok();
            if !replay.is_empty() {
                apply_dirs(&shared, &tx, replay.into_iter().collect());
            }
            // A rescan asked for while this one ran (exclusion change, watcher event)
            // runs now; an abandoned scan leaves the flag for the newest one.
            if shared.rescan_pending.swap(false, Ordering::SeqCst) {
                start_rescan(&shared, &tx);
            }
        }
    });
    true
}

/// Starts a rescan; when one is already running, queues this one to run when it finishes.
/// For changes that must not be lost (exclusions, live-update events) — unlike the periodic
/// timer, which a running scan already covers.
pub fn rescan_or_queue(shared: &Arc<Shared>, tx: &Sender<Msg>) {
    if !start_rescan(shared, tx) {
        shared.rescan_pending.store(true, Ordering::SeqCst);
    }
}

/// Applies one incremental update: re-reads only the directories the live watcher
/// reported, instead of rebuilding the whole index. Runs on its own thread.
///
/// The update mutates the index in place, which needs it uniquely owned. Every reader —
/// search tasks, window reads — clones the [`Arc`] under the same lock the mutation
/// holds, and [`Arc::get_mut`] only succeeds while no clone exists: a clone can neither
/// be created mid-mutation nor coexist with one, so no reader can observe a half-applied
/// update. When the index cannot be taken within the deadline, or the update reports it
/// could not keep up with the burst, a full rescan follows.
pub fn apply_dirs(shared: &Arc<Shared>, tx: &Sender<Msg>, dirs: Vec<PathBuf>) {
    let (shared, tx) = (shared.clone(), tx.clone());
    std::thread::spawn(move || {
        // The same rules a fresh scan applies: the user's excludes, and no walk into
        // another mount point. Read before touching the index lock — no nesting.
        let excludes = shared.settings.lock().unwrap().excludes.clone();
        let (_, all_mounts) = index::mounts();
        if let Some(q) = shared.scan_dirs.lock().unwrap().as_mut() {
            q.extend(dirs.iter().cloned());
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        let stats = loop {
            let mut guard = shared.index.lock().unwrap();
            let Some(idx) = Arc::get_mut(&mut guard) else {
                drop(guard);
                if Instant::now() >= deadline {
                    if std::env::var_os("ANYTHING_WATCH_DEBUG").is_some() {
                        eprintln!("apply_dirs: index still busy after 2s; full rescan queued");
                    }
                    rescan_or_queue(&shared, &tx);
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let held = Instant::now();
            let stats = idx.update_dirs(&dirs, &UpdateCtx { excludes: &excludes, skip: &all_mounts });
            break (stats, held.elapsed());
        }; // the index lock is released here
        let (stats, held) = stats;
        if std::env::var_os("ANYTHING_WATCH_DEBUG").is_some() {
            eprintln!(
                "apply_dirs: {} dir(s) -> +{} -{} ({} unresolved), index locked {:?}{}",
                dirs.len(),
                stats.added,
                stats.removed,
                stats.unresolved,
                held,
                if stats.fallback { " [fallback -> full rescan]" } else { "" }
            );
        }
        // Windows re-search against the updated index…
        tx.send_blocking(Msg::IndexReady).ok();
        // …and a full rescan repairs the rest when the update gave up on part of the
        // burst (queue overflow, unresolvable paths, too many closure rounds).
        if stats.fallback || stats.unresolved * 2 > dirs.len() {
            rescan_or_queue(&shared, &tx);
        }
    });
}

/// Rescans if the index is older than STALE_AFTER (called whenever the window is shown).
pub fn rescan_if_stale(shared: &Arc<Shared>, tx: &Sender<Msg>) {
    if shared.last_scan.lock().unwrap().is_none_or(|t| t.elapsed() > STALE_AFTER) {
        start_rescan(shared, tx);
    }
}