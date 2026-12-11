//! Anything: tray daemon + instant file name search window.
//!
//! Running the binary while an instance is already running toggles that instance's window
//! (this is what the global shortcut runs). `--background` starts it in the tray only.

use anything::app::{
    cache_path, rescan_if_stale, start_rescan, Msg, Shared, APP_ID, APP_NAME, RESCAN_INTERVAL,
};
use anything::index::Index;
use anything::{hotkey, icons, settings, ui, watch};
use async_channel::Sender;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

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

fn socket_path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir).join("anything.sock"),
        None => std::env::temp_dir().join(format!("anything-{}.sock", unsafe { libc::getuid() })),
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
    // First run (no settings file): the first window asks about live updates before the
    // helper is allowed to start, so no password prompt appears unannounced.
    let first_run = !settings::Settings::exists();
    let cached = Index::load(&cache_path()).unwrap_or_default();
    let shared = Arc::new(Shared {
        index: Mutex::new(Arc::new(cached)),
        settings: Mutex::new(settings::Settings::load()),
        first_run: AtomicBool::new(first_run),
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
    {
        // Periodic freshness: the window-show rescan only runs while a window exists, and a
        // window left open never rescans on its own. Also the watchdog for stuck scans.
        let (tx, shared) = (tx.clone(), shared.clone());
        std::thread::spawn(move || loop {
            std::thread::sleep(RESCAN_INTERVAL);
            start_rescan(&shared, &tx);
        });
    }
    // Live updates: first run waits for the in-app question; later runs start the root
    // helper when the setting is on (pkexec prompts at most once per login session).
    if !first_run && shared.settings.lock().unwrap().live_updates && watch::helper_available() {
        if let Err(e) = watch::start(&shared, &tx) {
            eprintln!("live updates unavailable: {e}");
        }
    }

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
            Ok(Msg::IndexReady) | Ok(Msg::NetDone(_)) => false,
            Ok(Msg::Quit) | Err(_) => break,
        };
    }
    watch::stop(&shared);
    std::fs::remove_file(&sock).ok();
}