//! Anything: tray daemon + instant file name search window.
//!
//! Running the binary while an instance is already running toggles that instance's window
//! (this is what the global shortcut runs). `--background` starts it in the tray only.

mod autostart;
mod hotkey;
mod icons;
mod index;
mod query;
mod settings;
mod text_input;
mod ui;

use async_channel::Sender;
use index::Index;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// App ID for the portal and the Wayland app_id; matches the installed .desktop file name.
pub const APP_ID: &str = "io.github.kmmuntasir.Anything";
pub const APP_NAME: &str = "Anything";

/// Rescan when the window is shown and the index is older than this.
const STALE_AFTER: Duration = Duration::from_secs(120);

#[derive(Clone, Debug)]
pub enum Msg {
    /// Show or hide the window. Carries an XDG activation token when the trigger provided one.
    Toggle(Option<String>),
    Rescan,
    Quit,
    IndexReady,
}

#[derive(Default)]
pub struct Shared {
    pub settings: Mutex<settings::Settings>,
    /// The global shortcut as the desktop reports it, e.g. "Ctrl+Alt+space".
    pub hotkey_desc: Mutex<String>,
    pub index: Mutex<Arc<Index>>,
    pub scanning: AtomicBool,
    pub last_scan: Mutex<Option<Instant>>,
}

fn cache_path() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"))
        .join("anything/index.bin")
}

fn socket_path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir).join("anything.sock"),
        None => std::env::temp_dir().join(format!("anything-{}.sock", unsafe { libc::getuid() })),
    }
}

/// Rebuilds the index on a background thread unless a scan is already running.
pub fn start_rescan(shared: &Arc<Shared>, tx: &Sender<Msg>) {
    if shared.scanning.swap(true, Ordering::SeqCst) {
        return;
    }
    let (shared, tx) = (shared.clone(), tx.clone());
    std::thread::spawn(move || {
        let t = Instant::now();
        // Own pool, so searches on the global rayon pool never wait behind blocked directory reads.
        let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().expect("thread pool");
        let idx = pool.install(index::scan);
        eprintln!("indexed {} objects in {:.1?}", idx.len(), t.elapsed());
        if let Err(e) = idx.save(&cache_path()) {
            eprintln!("could not save index cache: {e}");
        }
        *shared.index.lock().unwrap() = Arc::new(idx);
        *shared.last_scan.lock().unwrap() = Some(Instant::now());
        shared.scanning.store(false, Ordering::SeqCst);
        tx.send_blocking(Msg::IndexReady).ok();
    });
}

/// Registers the global shortcut through the XDG GlobalShortcuts portal (Wayland has no other
/// way; GNOME asks the user to confirm it once) and turns every press into a Toggle.
fn global_shortcut(tx: Sender<Msg>, shared: Arc<Shared>) -> ashpd::Result<()> {
    use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut, Shortcut};
    use futures::StreamExt;
    // "Press <Control><Alt>space" -> "Ctrl+Alt+space"
    let describe = |list: &[Shortcut]| {
        let desc = list.first().map(|s| s.trigger_description()).unwrap_or_default();
        let desc = desc.strip_prefix("Press ").unwrap_or(desc);
        [("<Control>", "Ctrl+"), ("<Alt>", "Alt+"), ("<Shift>", "Shift+"), ("<Super>", "Super+")]
            .iter()
            .fold(desc.to_string(), |d, (from, to)| d.replace(from, to))
    };
    enum Event {
        Pressed(Option<String>),
        Changed(String),
    }
    futures::executor::block_on(async {
        let portal = GlobalShortcuts::new().await?;
        let session = portal.create_session().await?;
        let presses = portal.receive_activated().await?.map(|press| {
            // GNOME sends a token with each press; it lets the window take focus.
            let token = press.options().get("activation_token");
            Event::Pressed(token.and_then(|v| v.downcast_ref::<&str>().ok()).map(String::from))
        });
        let changes = portal.receive_shortcuts_changed().await?.map(|c| Event::Changed(describe(c.shortcuts())));
        let preferred = shared.settings.lock().unwrap().hotkey.clone();
        let toggle = NewShortcut::new("toggle", hotkey::description()).preferred_trigger(preferred.as_str());
        let bound = portal.bind_shortcuts(&session, &[toggle], None).await?.response()?;
        *shared.hotkey_desc.lock().unwrap() = describe(bound.shortcuts());
        let mut events = futures::stream::select(presses, changes);
        while let Some(event) = events.next().await {
            match event {
                Event::Pressed(token) => tx.send_blocking(Msg::Toggle(token)).ok(),
                Event::Changed(desc) => {
                    *shared.hotkey_desc.lock().unwrap() = desc;
                    None
                }
            };
        }
        drop(session);
        Ok(())
    })
}

/// Rescans if the index is older than STALE_AFTER (called whenever the window is shown).
pub fn rescan_if_stale(shared: &Arc<Shared>, tx: &Sender<Msg>) {
    if shared.last_scan.lock().unwrap().is_none_or(|t| t.elapsed() > STALE_AFTER) {
        start_rescan(shared, tx);
    }
}

struct Tray(Sender<Msg>);

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "anything".into()
    }
    fn title(&self) -> String {
        APP_NAME.into()
    }
    fn icon_name(&self) -> String {
        APP_ID.into() // installed into the hicolor icon theme
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        self.0.send_blocking(Msg::Toggle(ksni::current_xdg_activation_token())).ok();
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let item = |label: &str, msg: Msg| {
            let msg = move || match &msg {
                Msg::Toggle(_) => Msg::Toggle(ksni::current_xdg_activation_token()),
                m => m.clone(),
            };
            ksni::menu::StandardItem {
                label: label.into(),
                activate: Box::new(move |t: &mut Self| {
                    t.0.send_blocking(msg()).ok();
                }),
                ..Default::default()
            }
            .into()
        };
        vec![
            item("Show / Hide", Msg::Toggle(None)),
            item("Rescan Now", Msg::Rescan),
            ksni::MenuItem::Separator,
            item("Quit", Msg::Quit),
        ]
    }
}

fn main() {
    let background = std::env::args().any(|a| a == "--background");
    let sock = socket_path();

    // Already running: ask that instance to toggle its window, then exit.
    if let Ok(mut s) = UnixStream::connect(&sock) {
        if !background {
            // Launchers (dock, app grid) give us a token; pass it on so the window gets focus.
            let token = std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default();
            s.write_all(format!("toggle {token}").as_bytes()).ok();
        }
        return;
    }
    std::fs::remove_file(&sock).ok();
    let listener = UnixListener::bind(&sock).unwrap_or_else(|e| {
        eprintln!("cannot listen on {}: {e}", sock.display());
        std::process::exit(1);
    });

    let (tx, rx) = async_channel::unbounded();
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let mut cmd = String::new();
                conn.take(4096).read_to_string(&mut cmd).ok();
                if let Some(rest) = cmd.strip_prefix("toggle") {
                    let token = rest.trim();
                    tx.send_blocking(Msg::Toggle((!token.is_empty()).then(|| token.to_string()))).ok();
                }
            }
        });
    }

    // Must precede any other portal call made by this process (gpui uses portals too).
    let app_id = ashpd::AppID::try_from(APP_ID).expect("valid app id");
    if let Err(e) = futures::executor::block_on(ashpd::register_host_app(app_id)) {
        eprintln!("portal registry unavailable: {e}");
    }

    use ksni::blocking::TrayMethods;
    // Assume a tray host: the tray then shows up whenever one appears (e.g. the GNOME extension).
    let _tray = Tray(tx.clone())
        .assume_sni_available(true)
        .spawn()
        .inspect_err(|e| eprintln!("no system tray: {e}"))
        .ok();

    std::thread::spawn(|| icons::icon_for("warm-up.txt", false)); // load the icon theme early
    let cached = Index::load(&cache_path()).unwrap_or_default();
    let shared = Arc::new(Shared {
        index: Mutex::new(Arc::new(cached)),
        settings: Mutex::new(settings::Settings::load()),
        ..Default::default()
    });
    {
        let (tx, shared) = (tx.clone(), shared.clone());
        std::thread::spawn(move || {
            if let Err(e) = global_shortcut(tx, shared) {
                eprintln!("global shortcut unavailable ({e}); bind a key to run `anything`");
            }
        });
    }
    start_rescan(&shared, &tx);

    let mut show = !background;
    loop {
        if show {
            rescan_if_stale(&shared, &tx);
            if ui::run(shared.clone(), tx.clone(), rx.clone()) {
                break;
            }
        }
        show = match rx.recv_blocking() {
            Ok(Msg::Toggle(token)) => {
                *gpui::ACTIVATION_TOKEN.lock().unwrap() = token;
                true
            }
            Ok(Msg::Rescan) => {
                start_rescan(&shared, &tx);
                false
            }
            Ok(Msg::IndexReady) => false,
            Ok(Msg::Quit) | Err(_) => break,
        };
    }
    std::fs::remove_file(&sock).ok();
}
