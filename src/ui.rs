//! The search window: menu bar, search box, result list and status bar.
//! Hiding closes the window so only the tray icon remains; the next show opens a new window
//! where the last one was.

use crate::hotkey::Hotkey;
use crate::index::Index;
use crate::text_input::{self, InputColors, TextInput};
use crate::settings::{Settings, SortKey, Theme};
use crate::{watch, APP_NAME, Msg, Shared};
use async_channel::{Receiver, Sender};
use gpui::{
    App, Application, Bounds, ClickEvent, ClipboardItem, Context, Decorations, Entity, FocusHandle,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, ResizeEdge,
    ScrollStrategy, Size, Subscription, Task, UniformListScrollHandle, Window, WindowAppearance,
    WindowBounds, WindowDecorations, WindowOptions, anchored, deferred, div, img, prelude::*, px,
    rgb, rgba, size, uniform_list,
};
use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

/// Sorting by size or date reads every result from disk; above this many results the list
/// stays sorted by name and the status bar says why.
const STAT_SORT_LIMIT: usize = 100_000;
const SCROLLBAR_W: f32 = 14.;
const ROW_H: f32 = 22.;
const PAGE: usize = 20;

#[derive(Clone, Copy)]
struct Colors {
    bg: u32,
    text: u32,
    dim: u32,
    chrome: u32,
    border: u32,
    selected: u32,
    hover: u32,
    input_border: u32,
}

const LIGHT: Colors = Colors {
    bg: 0xffffff,
    text: 0x1e1e1e,
    dim: 0x6b6b6b,
    chrome: 0xf3f3f3,
    border: 0xe0e0e0,
    selected: 0xcce8ff,
    hover: 0xe5f3ff,
    input_border: 0x7a7a7a,
};

const DARK: Colors = Colors {
    bg: 0x1f1f1f,
    text: 0xe4e4e4,
    dim: 0x9a9a9a,
    chrome: 0x2b2b2b,
    border: 0x3d3d3d,
    selected: 0x264f78,
    hover: 0x2d3540,
    input_border: 0x6e6e6e,
};

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Open,
    OpenPath,
    CopyName,
    CopyPath,
    Paste,
    ClearSearch,
    HideWindow,
    Exit,
    SetTheme(Theme),
    Refresh,
    MatchCase,
    MatchPath,
    MatchWord,
    GlobalShortcut,
    StartWithSystem,
    Settings,
    ExcludeFolder,
    SearchSyntax,
    About,
}

/// A menu entry: label, shortcut text, action. `None` is a separator.
type Item = Option<(&'static str, &'static str, Action)>;

const MENUS: &[(&str, &[Item])] = &[
    ("File", &[
        Some(("Open", "Enter", Action::Open)),
        Some(("Open Path", "Ctrl+Enter", Action::OpenPath)),
        None,
        Some(("Close Window", "Esc", Action::HideWindow)),
        Some(("Exit", "Ctrl+Q", Action::Exit)),
    ]),
    ("Edit", &[
        Some(("Copy Name", "", Action::CopyName)),
        Some(("Copy Full Path", "Ctrl+Shift+C", Action::CopyPath)),
        Some(("Paste", "Ctrl+V", Action::Paste)),
        None,
        Some(("Clear Search", "Ctrl+Backspace", Action::ClearSearch)),
    ]),
    ("View", &[
        Some(("System Theme", "", Action::SetTheme(Theme::System))),
        Some(("Light Theme", "", Action::SetTheme(Theme::Light))),
        Some(("Dark Theme", "", Action::SetTheme(Theme::Dark))),
        None,
        Some(("Refresh", "F5", Action::Refresh)),
    ]),
    ("Search", &[
        Some(("Match Case", "Ctrl+I", Action::MatchCase)),
        Some(("Match Path", "Ctrl+U", Action::MatchPath)),
        Some(("Match Whole Word", "Ctrl+W", Action::MatchWord)),
    ]),
    ("Tools", &[
        Some(("Global Shortcut…", "", Action::GlobalShortcut)),
        Some(("Start with System", "", Action::StartWithSystem)),
        None,
        Some(("Settings…", "", Action::Settings)),
    ]),
    ("Help", &[
        Some(("Search Syntax", "", Action::SearchSyntax)),
        Some(("About Anything", "", Action::About)),
    ]),
];

const SYNTAX: &str = "Type part of a file or folder name; results update as you type.\n\n\
    foo bar             names containing both foo and bar\n\
    \"foo bar\"            one phrase, spaces included\n\
    music/ flac         a term with / is matched against the full path\n\
    parent:Music/ flac  only under folders whose path contains Music/\n\
    ext:mp3|ogg         only .mp3 and .ogg files\n\
    -draft              exclude names containing draft\n\
    *.rs   ?ook         * matches any text, ? one character (whole name)\n\
    size:>10mb          larger than 10mb (also <1gb, 1gb..2gb, 100b exact; 1024-based)\n\
    dm:today            modified today (also this-week, >2024-01-01, 2024-01-01..2024-06-30)\n\n\
    Search > Match Case (Ctrl+I) makes matching case-sensitive.\n\
    Search > Match Path (Ctrl+U) matches every term against the full path.\n\
    Search > Match Whole Word (Ctrl+W) matches whole words only.";

/// The right-click menu of a result row, plus the dynamic "Exclude Folder" item.
const CONTEXT_ITEMS: &[Item] = &[
    Some(("Open", "Enter", Action::Open)),
    Some(("Open Containing Folder", "Ctrl+Enter", Action::OpenPath)),
    None,
    Some(("Copy Name", "", Action::CopyName)),
    Some(("Copy Full Path", "Ctrl+Shift+C", Action::CopyPath)),
];

#[derive(Clone, PartialEq)]
enum Dialog {
    Syntax,
    About,
    /// Waiting for the new global shortcut to be pressed.
    Shortcut,
    /// First-run question about the root live-update helper.
    LiveUpdates,
    /// Starting the live-update helper failed; explains why.
    LiveUpdatesError(String),
    /// Live Updates, Excluded Folders and Network Folders in one dialog.
    Settings,
}

struct SearchView {
    shared: Arc<Shared>,
    tx: Sender<Msg>,
    quit: Rc<Cell<bool>>,
    /// Mirror of the input's text, used for searching and the window title.
    query: String,
    input: Entity<TextInput>,
    /// Path input of the Settings dialog's Excluded Folders tab.
    excl_input: Entity<TextInput>,
    /// URL input of the Settings dialog's Network Folders tab.
    net_input: Entity<TextInput>,
    /// Selected tab of the Settings dialog: 0 live updates, 1 exclusions, 2 network.
    settings_tab: usize,
    /// Status or error line of the Network Folders tab.
    net_msg: Option<String>,
    /// True while gio is mounting a share; Add ignores clicks until it finishes.
    net_busy: bool,
    /// Result of the last shortcut change, shown in the Global Shortcut dialog.
    shortcut_msg: Option<String>,
    results: Arc<Vec<u32>>,
    selected: usize,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    search_task: Option<Task<()>>,
    /// Size and mtime of rows already shown, filled lazily (one stat per visible row).
    meta: HashMap<u32, Option<(u64, i64)>>,
    open_menu: Option<usize>,
    /// Keyboard-highlighted entry of the open menu.
    menu_hl: Option<usize>,
    /// Open right-click menu of a result row, at its position in the window.
    context_menu: Option<Point<Pixels>>,
    dialog: Option<Dialog>,
    title: String,
    dark: bool,
    /// Set when the chosen sort could not be applied (too many results to sort by size/date).
    sort_note: Option<String>,
    drag: Option<Drag>,
    _subscriptions: Vec<Subscription>,
}

/// A mouse drag in progress.
#[derive(Clone, Copy)]
enum Drag {
    /// Resizing a column by its header's right edge.
    Column { col: usize, start_x: Pixels, start_w: f32 },
    /// Moving the scrollbar thumb; `grab` is where the thumb was taken, from its top.
    Thumb { grab: Pixels },
}

/// The scrollbar's geometry from the list's last layout.
struct ScrollGeometry {
    track: Bounds<Pixels>,
    max: Pixels,
    thumb_top: Pixels,
    thumb_h: Pixels,
}

impl SearchView {
    fn settings(&self) -> Settings {
        self.shared.settings.lock().unwrap().clone()
    }

    fn update_settings(&mut self, f: impl FnOnce(&mut Settings)) {
        let mut s = self.shared.settings.lock().unwrap();
        f(&mut s);
        s.save();
    }

    /// A stable snapshot of the current index. The live index lives behind
    /// [`Shared::index`]: full rescans swap it wholesale, incremental live updates mutate
    /// it in place under the lock. Cloning the [`Arc`] takes the lock for microseconds,
    /// and every read then works against its own copy — so reads never observe a
    /// half-applied update.
    fn index(&self) -> Arc<Index> {
        self.shared.index.lock().unwrap().clone()
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let index = self.index();
        let query = self.query.clone();
        let s = self.settings();
        self.search_task = Some(cx.spawn(async move |this, cx| {
            let (results, note) = cx
                .background_spawn(async move {
                    let t = std::time::Instant::now();
                    let q = crate::query::Query::parse(&query, s.match_case, s.match_path, s.match_word);
                    let mut results = index.search(&query, s.match_case, s.match_path, s.match_word, &s.excludes);
                    // size:/dm: filters read each candidate's metadata; the name pass has
                    // already narrowed the list down to them.
                    let mut note = filter_meta(&index, &q, &mut results);
                    if let Some(n) = sort_results(&index, &mut results, s.sort) {
                        note = Some(n);
                    }
                    if std::env::var_os("ANYTHING_WATCH_DEBUG").is_some() {
                        eprintln!("search {query:?}: {} results in {:?}", results.len(), t.elapsed());
                    }
                    (results, note)
                })
                .await;
            this.update(cx, |this, cx| {
                this.sort_note = note;
                this.results = Arc::new(results);
                this.select(0);
                cx.notify();
            })
            .ok();
        }));
    }

    /// The index is newer (full rescan or incremental live update): re-search against
    /// it. Reads always snapshot the current index, so nothing else needs refreshing
    /// here but the lazily filled metadata cache.
    fn reload_index(&mut self, cx: &mut Context<Self>) {
        self.meta.clear();
        self.search(cx);
    }

    fn select(&mut self, ix: usize) {
        self.selected = ix.min(self.results.len().saturating_sub(1));
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Top);
    }

    fn selected_id(&self) -> Option<u32> {
        self.results.get(self.selected).copied()
    }

    /// The right-click menu of a result row: the static items, plus "Exclude Folder"
    /// when a row is selected.
    fn context_items(&self) -> Vec<Item> {
        let mut items = CONTEXT_ITEMS.to_vec();
        if self.selected_id().is_some() {
            items.push(Some(("Exclude Folder", "", Action::ExcludeFolder)));
        }
        items
    }

    /// Opens or closes a menu. While a menu or dialog is open the window itself holds the
    /// keyboard focus, so arrow keys drive the menu instead of the text input.
    fn set_menu(&mut self, menu: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.open_menu = menu;
        self.context_menu = None;
        self.menu_hl = None;
        self.refocus(window, cx);
        cx.notify();
    }

    /// Opens or closes the right-click menu of a result row.
    fn set_context_menu(&mut self, pos: Option<Point<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        self.open_menu = None;
        self.context_menu = pos;
        self.menu_hl = None;
        self.refocus(window, cx);
        cx.notify();
    }

    fn set_dialog(&mut self, dialog: Option<Dialog>, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = dialog;
        self.shortcut_msg = None;
        self.refocus(window, cx);
        cx.notify();
    }

    /// Hides a path (and everything under it) from the index. The rows disappear at once:
    /// the search filter applies the exclusion immediately, and the next scheduled rebuild
    /// leaves the paths out of the index and its cache — no rescan is needed for the
    /// exclusion to take effect.
    fn add_exclusion(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.update_settings(|s| {
            if !s.excludes.contains(&path) {
                s.excludes.push(path);
            }
        });
        self.search(cx);
    }

    /// Shows a previously excluded path again. If no rebuild has run since the exclusion,
    /// the index still holds the entries and they come back at once; otherwise the queued
    /// rescan re-indexes the folder from disk.
    fn remove_exclusion(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.update_settings(|s| s.excludes.retain(|e| e != path));
        self.search(cx);
        crate::rescan_or_queue(&self.shared, &self.tx);
    }

    /// Turns live updates on or off. Turning on starts the root helper, which may prompt
    /// for a password; a failure turns the setting back off and explains why.
    fn set_live_updates(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.update_settings(|s| s.live_updates = on);
        let result = if on {
            watch::start(&self.shared, &self.tx)
        } else {
            watch::stop(&self.shared);
            Ok(())
        };
        if let Err(e) = result {
            self.update_settings(|s| s.live_updates = false);
            self.set_dialog(Some(Dialog::LiveUpdatesError(e)), window, cx);
        }
        cx.notify();
    }

    /// Keys while the Settings dialog is open. The Excluded Folders and Network Folders
    /// tabs host text inputs, so their keys must reach the input; other keys are swallowed.
    fn settings_key(&mut self, key: &str, plain_enter: bool, window: &mut Window, cx: &mut Context<Self>) {
        if key == "escape" {
            cx.stop_propagation();
            return self.set_dialog(None, window, cx);
        }
        if plain_enter {
            cx.stop_propagation();
            match self.settings_tab {
                1 => {
                    let text = self.excl_input.read(cx).text().trim().to_string();
                    if !text.is_empty() {
                        self.excl_input.update(cx, |i, cx| i.set_text("", cx));
                        self.add_exclusion(PathBuf::from(text), cx);
                        cx.notify();
                    }
                }
                2 => {
                    let url = self.net_input.read(cx).text().trim().to_string();
                    if !url.is_empty() {
                        self.net_input.update(cx, |i, cx| i.set_text("", cx));
                        self.add_network(url, cx);
                    }
                }
                _ => self.set_dialog(None, window, cx),
            }
            return;
        }
        // Let typing reach the tab's text input; the other tabs keep the window quiet.
        if self.settings_tab != 1 && self.settings_tab != 2 {
            cx.stop_propagation();
        }
    }

    /// The Settings dialog: Live Updates, Excluded Folders and Network Folders tabs.
    fn render_settings(&self, c: Colors, cx: &mut Context<Self>) -> impl IntoElement {
        const TABS: [&str; 3] = ["Live Updates", "Excluded Folders", "Network Folders"];
        div()
            .id("dialog-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000055))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(640.))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .bg(rgb(c.bg))
                    .border_1()
                    .border_color(rgb(c.border))
                    .shadow_lg()
                    .child(div().font_weight(gpui::FontWeight::BOLD).child("Settings"))
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .children(TABS.iter().enumerate().map(|(n, label)| {
                                let active = self.settings_tab == n;
                                div()
                                    .id(("settings-tab", n))
                                    .px_3()
                                    .py_1()
                                    .text_sm()
                                    .bg(if active { rgb(c.selected) } else { rgb(c.bg) })
                                    .hover(|d| d.bg(rgb(c.hover)))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.settings_tab = n;
                                        this.focus_tab_input(n, window, cx);
                                        cx.notify();
                                    }))
                                    .child(label.to_string())
                            })),
                    )
                    .child(match self.settings_tab {
                        0 => self.settings_live_tab(c, cx).into_any_element(),
                        1 => self.settings_excludes_tab(c, cx).into_any_element(),
                        _ => self.settings_network_tab(c, cx).into_any_element(),
                    })
                    .child(div().flex().justify_end().child(
                        self.dialog_button("Close", "dialog-ok", c, cx, |this, window, cx| {
                            this.set_dialog(None, window, cx);
                        }),
                    )),
            )
    }

    fn focus_tab_input(&self, tab: usize, window: &mut Window, cx: &mut Context<Self>) {
        match tab {
            1 => window.focus(&self.excl_input.read(cx).focus_handle),
            2 => window.focus(&self.net_input.read(cx).focus_handle),
            _ => window.focus(&self.focus),
        }
    }

    fn settings_live_tab(&self, c: Colors, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.settings().live_updates;
        let running = self.shared.watcher.lock().unwrap().is_some();
        let status = if live && running {
            "On: the index follows file changes as they happen."
        } else if live {
            "On, but the helper is not running — starting it may have failed."
        } else if !watch::helper_available() {
            "Off. The helper is not installed: install the .deb package to enable live updates."
        } else {
            "Off: the index is rebuilt every 10 minutes, when the window opens, and on F5."
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_sm().child(status))
            .child(
                div()
                    .text_sm()
                    .child("Live updates use a small root helper (fanotify) started through polkit; the desktop asks for the password once per login session."),
            )
            .child(div().flex().justify_end().gap_2().child(if live {
                self.dialog_button("Turn off", ("live-off", 0usize), c, cx, |this, window, cx| {
                    this.set_live_updates(false, window, cx);
                })
                .into_any_element()
            } else {
                self.dialog_button("Turn on", ("live-on", 0usize), c, cx, |this, window, cx| {
                    this.set_live_updates(true, window, cx);
                })
                .into_any_element()
            }))
    }

    fn settings_excludes_tab(&self, c: Colors, cx: &mut Context<Self>) -> impl IntoElement {
        let excludes = self.settings().excludes;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_sm().child("These folders, and everything under them, are hidden from search."))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(self.excl_input.clone()))
                    .child(self.dialog_button("Add", ("excl-add", 0usize), c, cx, |this, _, cx| {
                        let text = this.excl_input.read(cx).text().trim().to_string();
                        if !text.is_empty() {
                            this.excl_input.update(cx, |i, cx| i.set_text("", cx));
                            this.add_exclusion(PathBuf::from(text), cx);
                            cx.notify();
                        }
                    })),
            )
            .child(if excludes.is_empty() {
                div()
                    .text_sm()
                    .child("Nothing excluded yet. Add a path above, or right-click a result and choose Exclude Folder.")
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(excludes.into_iter().enumerate().map(|(n, p)| {
                        let shown = p.display().to_string();
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            // Long paths are truncated with an ellipsis, like the results list:
                            // min_w_0 lets the label shrink instead of pushing past the dialog.
                            .child(div().flex_1().min_w_0().text_sm().overflow_hidden().whitespace_nowrap().text_ellipsis().child(shown))
                            .child(self.dialog_button("✕", ("excl-remove", n), c, cx, move |this, _, cx| {
                                this.remove_exclusion(&p, cx);
                                cx.notify();
                            }))
                            .into_any_element()
                    }))
                    .into_any_element()
            })
    }

    fn settings_network_tab(&self, c: Colors, cx: &mut Context<Self>) -> impl IntoElement {
        let network = self.settings().network;
        let detected = crate::index::network_mounts();
        let msg = self.net_msg.clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_sm().child(
                "Shares the desktop mounts for Anything (SMB, FTP and SFTP through gio). Mounted shares are indexed like local drives.",
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(self.net_input.clone()))
                    .child(self.dialog_button("Add", ("net-add", 0usize), c, cx, |this, _, cx| {
                        let url = this.net_input.read(cx).text().trim().to_string();
                        if !url.is_empty() {
                            this.net_input.update(cx, |i, cx| i.set_text("", cx));
                            this.add_network(url, cx);
                        }
                    })),
            )
            .child(div().text_sm().min_h(px(8.)).child(msg.unwrap_or_default()))
            .child(if network.is_empty() && detected.is_empty() {
                div()
                    .text_sm()
                    .child("No network folders yet. Add a smb://server/share or ftp://host/… address above.")
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(network.into_iter().enumerate().map(|(n, (url, mount))| {
                        let state = if Path::new(&mount).is_dir() { "mounted" } else { "not mounted" };
                        let label = format!("{url}  ({state})");
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().text_sm().overflow_hidden().whitespace_nowrap().text_ellipsis().child(label))
                            .child(self.dialog_button("Remove", ("net-remove", n), c, cx, move |this, _, cx| {
                                this.remove_network(&url);
                                cx.notify();
                            }))
                            .into_any_element()
                    }))
                    .children(detected.into_iter().map(|(source, mount)| {
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(format!("{source}  →  {}", mount.display())),
                            )
                            .child(div().flex_none().text_sm().child("indexed"))
                            .into_any_element()
                    }))
                    .into_any_element()
            })
    }

    /// Adds a network folder: the desktop (gio) mounts the share, the new mount point is
    /// discovered and saved, and a queued rescan indexes it. Mounting runs on a thread —
    /// the desktop may be showing a credential prompt.
    fn add_network(&mut self, url: String, cx: &mut Context<Self>) {
        if self.net_busy {
            return;
        }
        let url = url.trim().trim_end_matches('/').to_string();
        if !url.starts_with("smb://") && !url.starts_with("ftp://") && !url.starts_with("sftp://") {
            self.net_msg = Some("Enter a smb://server/share, ftp://host/… or sftp://host/… address.".into());
            cx.notify();
            return;
        }
        if self.settings().network.iter().any(|(u, _)| *u == url) {
            self.net_msg = Some("That network folder is already added.".into());
            cx.notify();
            return;
        }
        self.net_busy = true;
        self.net_msg = Some("Mounting… the desktop may ask for the share's password.".into());
        cx.notify();
        let (shared, tx) = (Arc::clone(&self.shared), self.tx.clone());
        std::thread::spawn(move || {
            match mount_network(&url) {
                Ok(mount) => {
                    {
                        let mut s = shared.settings.lock().unwrap();
                        if !s.network.iter().any(|(u, _)| *u == url) {
                            s.network.push((url.clone(), mount));
                        }
                        s.save();
                    }
                    crate::rescan_or_queue(&shared, &tx);
                    tx.send_blocking(Msg::NetDone(None)).ok();
                }
                Err(e) => {
                    tx.send_blocking(Msg::NetDone(Some(e))).ok();
                }
            }
        });
    }

    /// Forgets a network folder and unmounts it; a queued rescan drops it from the index.
    fn remove_network(&mut self, url: &str) {
        self.update_settings(|s| s.network.retain(|(u, _)| u != url));
        let (shared, tx) = (Arc::clone(&self.shared), self.tx.clone());
        let url = url.to_string();
        std::thread::spawn(move || {
            let _ = std::process::Command::new("gio").arg("mount").arg("-u").arg(&url).status();
            crate::rescan_or_queue(&shared, &tx);
        });
    }

    /// A dialog button, styled like the single OK button dialogs used to have.
    fn dialog_button(
        &self,
        label: &'static str,
        id: impl Into<gpui::ElementId>,
        c: Colors,
        cx: &mut Context<Self>,
        f: impl Fn(&mut SearchView, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .px_4()
            .py_1()
            .border_1()
            .border_color(rgb(c.input_border))
            .hover(|d| d.bg(rgb(c.hover)))
            .on_click(cx.listener(move |this, _, window, cx| f(this, window, cx)))
            .child(label)
    }

    fn refocus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_menu.is_some() || self.dialog.is_some() || self.context_menu.is_some() {
            window.focus(&self.focus);
        } else {
            window.focus(&self.input.read(cx).focus_handle);
        }
    }

    fn set_shortcut(&mut self, h: Hotkey, cx: &mut Context<Self>) {
        self.update_settings(|s| s.hotkey = h.portal());
        self.shortcut_msg = Some(format!("Setting {}…", h.label()));
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { crate::hotkey::apply_gnome(crate::APP_ID, &h).map(|_| h) }).await;
            this.update(cx, |this, cx| {
                this.shortcut_msg = Some(match result {
                    Ok(h) => format!("Global shortcut is now {}.", h.label()),
                    Err(e) => format!("Could not change it here ({e}). Change it in your desktop's keyboard settings."),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn hide(&self, window: &mut Window) {
        // The app keeps running; run() opens a new window on the next toggle.
        save_bounds(&self.shared, window);
        window.remove_window()
    }

    fn quit(&self, cx: &mut Context<Self>) {
        self.quit.set(true);
        cx.quit();
    }

    fn checked(&self, action: Action) -> Option<bool> {
        let s = self.settings();
        match action {
            Action::SetTheme(t) => Some(s.theme == t),
            Action::MatchCase => Some(s.match_case),
            Action::MatchPath => Some(s.match_path),
            Action::MatchWord => Some(s.match_word),
            Action::StartWithSystem => Some(crate::autostart::enabled()),
            _ => None,
        }
    }

    fn run_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        self.set_menu(None, window, cx);
        let selected = self.selected_id().map(|id| self.index().path(id));
        match action {
            Action::Open => selected.iter().for_each(|p| open_path(p)),
            Action::OpenPath => selected.iter().for_each(|p| open_location(p)),
            Action::CopyName => {
                if let Some(id) = self.selected_id() {
                    cx.write_to_clipboard(ClipboardItem::new_string(self.index().name(id)));
                }
            }
            Action::CopyPath => {
                if let Some(p) = selected {
                    cx.write_to_clipboard(ClipboardItem::new_string(p.to_string_lossy().into_owned()));
                }
            }
            Action::Paste => self.input.update(cx, |input, cx| input.paste(&text_input::Paste, window, cx)),
            Action::ClearSearch => self.input.update(cx, |input, cx| input.set_text("", cx)),
            Action::HideWindow => self.hide(window),
            Action::Exit => self.quit(cx),
            Action::SetTheme(t) => self.update_settings(|s| s.theme = t),
            Action::Refresh => {
                crate::start_rescan(&self.shared, &self.tx);
            }
            Action::MatchCase => {
                self.update_settings(|s| s.match_case = !s.match_case);
                self.search(cx);
            }
            Action::MatchPath => {
                self.update_settings(|s| s.match_path = !s.match_path);
                self.search(cx);
            }
            Action::MatchWord => {
                self.update_settings(|s| s.match_word = !s.match_word);
                self.search(cx);
            }
            Action::GlobalShortcut => self.set_dialog(Some(Dialog::Shortcut), window, cx),
            Action::StartWithSystem => crate::autostart::set(!crate::autostart::enabled()),
            Action::Settings => self.set_dialog(Some(Dialog::Settings), window, cx),
            Action::ExcludeFolder => {
                if let Some(id) = self.selected_id() {
                    // A folder excludes itself; a file excludes the folder around it.
                    let index = self.index();
                    let path = if index.is_dir(id) { index.path(id) } else { index.dir_path(id) };
                    self.add_exclusion(path, cx);
                }
            }
            Action::SearchSyntax => self.set_dialog(Some(Dialog::Syntax), window, cx),
            Action::About => self.set_dialog(Some(Dialog::About), window, cx),
        }
        cx.notify();
    }

    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let m = &k.modifiers;
        let key = k.key.as_str();
        if let Some(dialog) = self.dialog.clone() {
            if dialog == Dialog::Settings {
                let plain_enter = key == "enter" && !(m.control || m.alt || m.platform);
                return self.settings_key(key, plain_enter, window, cx);
            }
            cx.stop_propagation();
            // Plain Enter/Esc closes; Enter with modifiers may be the new shortcut.
            if key == "escape" || (key == "enter" && !(m.control || m.alt || m.platform)) {
                return self.set_dialog(None, window, cx);
            }
            if dialog == Dialog::Shortcut {
                match Hotkey::from_keystroke(k) {
                    Some(h) => self.set_shortcut(h, cx),
                    None if !matches!(key, "control" | "alt" | "shift" | "platform") => {
                        self.shortcut_msg = Some("Use Ctrl, Alt or Super with a key, or a function key.".into());
                        cx.notify();
                    }
                    None => {}
                }
            }
            return;
        }
        if let Some(menu) = self.open_menu {
            cx.stop_propagation();
            let items = MENUS[menu].1;
            match key {
                "escape" => return self.set_menu(None, window, cx),
                "down" => self.menu_hl = step_item(items, self.menu_hl, 1),
                "up" => self.menu_hl = step_item(items, self.menu_hl, -1),
                "left" | "right" => {
                    let d = if key == "left" { MENUS.len() - 1 } else { 1 };
                    self.open_menu = Some((menu + d) % MENUS.len());
                    self.menu_hl = None;
                }
                "enter" => {
                    if let Some(Some((_, _, action))) = self.menu_hl.map(|i| items[i]) {
                        return self.run_action(action, window, cx);
                    }
                }
                _ => {}
            }
            cx.notify();
            return;
        }
        if self.context_menu.is_some() {
            cx.stop_propagation();
            let items = self.context_items();
            match key {
                "escape" => return self.set_context_menu(None, window, cx),
                "down" => self.menu_hl = step_item(&items, self.menu_hl, 1),
                "up" => self.menu_hl = step_item(&items, self.menu_hl, -1),
                "enter" => {
                    if let Some(Some((_, _, action))) = self.menu_hl.and_then(|i| items.get(i).copied()) {
                        return self.run_action(action, window, cx);
                    }
                }
                _ => {}
            }
            cx.notify();
            return;
        }
        // Alt+F, Alt+E, ... open the menu with that initial.
        if m.alt && !m.control
            && let Some(i) = MENUS.iter().position(|(t, _)| t[..1].eq_ignore_ascii_case(key))
        {
            cx.stop_propagation();
            return self.set_menu(Some(i), window, cx);
        }
        let action = match key {
            "escape" => Some(Action::HideWindow),
            "q" if m.control => Some(Action::Exit),
            "enter" if m.control => Some(Action::OpenPath),
            "enter" => Some(Action::Open),
            "c" if m.control && m.shift => Some(Action::CopyPath),
            "f5" => Some(Action::Refresh),
            "i" if m.control => Some(Action::MatchCase),
            "u" if m.control => Some(Action::MatchPath),
            "w" if m.control => Some(Action::MatchWord),
            _ => None,
        };
        if let Some(action) = action {
            cx.stop_propagation();
            return self.run_action(action, window, cx);
        }
        match key {
            "up" => self.select(self.selected.saturating_sub(1)),
            "down" => self.select(self.selected + 1),
            "pageup" => self.select(self.selected.saturating_sub(PAGE)),
            "pagedown" => self.select(self.selected + PAGE),
            "home" if m.control => self.select(0),
            "end" if m.control => self.select(usize::MAX),
            // Everything else (typing, editing keys) belongs to the text input.
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn meta(&mut self, id: u32) -> Option<(u64, i64)> {
        let index = self.index();
        *self.meta.entry(id).or_insert_with(|| {
            use std::os::unix::fs::MetadataExt;
            let md = std::fs::symlink_metadata(index.path(id)).ok()?;
            Some((md.len(), md.mtime()))
        })
    }

    fn render_row(&mut self, ix: usize, c: Colors, cols: [f32; 3], cx: &mut Context<Self>) -> gpui::AnyElement {
        let id = self.results[ix];
        let index = self.index();
        let is_dir = index.is_dir(id);
        let meta = self.meta(id);
        let size = match meta {
            Some((len, _)) if !is_dir => kb(len),
            _ => String::new(),
        };
        let date = meta.map(|(_, t)| local_time(t)).unwrap_or_default();
        let name = index.name(id);
        let icon = crate::icons::icon_for(&name, is_dir);
        let dir = index.dir_path(id).to_string_lossy().into_owned();
        let selected = ix == self.selected;

        div()
            .id(ix)
            .h(px(ROW_H))
            .w_full()
            .flex()
            .items_center()
            .text_sm()
            .when(selected, |d| d.bg(rgb(c.selected)))
            .when(!selected, |d| d.hover(|d| d.bg(rgb(c.hover))))
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                this.refocus(window, cx);
                this.selected = ix;
                if ev.click_count() >= 2 {
                    open_path(&this.index().path(this.results[ix]));
                }
                cx.notify();
            }))
            // Right-click selects the row and opens its menu at the cursor.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.selected = ix;
                    this.set_context_menu(Some(ev.position), window, cx);
                }),
            )
            .child(
                column(cols[0])
                    .gap_1()
                    .child(match icon {
                        Some(path) => img(path).size(px(16.)).flex_none().into_any_element(),
                        None => div().size(px(16.)).flex_none().into_any_element(),
                    })
                    .child(div().overflow_hidden().text_ellipsis().child(name)),
            )
            .child(
                column(cols[1])
                    .id(("path", ix))
                    .child(div().overflow_hidden().text_ellipsis().child(dir))
                    // Double-clicking the path opens the containing folder with the item selected.
                    .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                        if ev.click_count() >= 2 {
                            open_location(&this.index().path(this.results[ix]));
                            cx.stop_propagation();
                        }
                    })),
            )
            .child(column(cols[2]).justify_end().pr_3().child(size))
            .child(div().flex_1().px_2().overflow_hidden().whitespace_nowrap().child(date))
            .into_any_element()
    }

    fn scroll_geometry(&self) -> Option<ScrollGeometry> {
        let state = self.scroll.0.borrow();
        let handle = &state.base_handle;
        let track = handle.bounds();
        let max = handle.max_offset().height;
        let view = track.size.height;
        if max <= px(0.) || view <= px(0.) {
            return None;
        }
        let thumb_h = (view * (view / (view + max))).max(px(24.)).min(view);
        let thumb_top = (view - thumb_h) * (-handle.offset().y / max).clamp(0., 1.);
        Some(ScrollGeometry { track, max, thumb_top, thumb_h })
    }

    /// Moves the thumb so that the point taken (`grab` below its top) is at `y`.
    fn drag_thumb(&mut self, y: Pixels, grab: Pixels, cx: &mut Context<Self>) {
        let Some(g) = self.scroll_geometry() else { return };
        let room = g.track.size.height - g.thumb_h;
        let ratio = if room > px(0.) { ((y - g.track.origin.y - grab) / room).clamp(0., 1.) } else { 0. };
        self.scroll.0.borrow().base_handle.set_offset(gpui::point(px(0.), -(g.max * ratio)));
        cx.notify();
    }

    fn end_drag(&mut self) {
        if let Some(Drag::Column { .. }) = self.drag.take() {
            self.shared.settings.lock().unwrap().save();
        }
    }

    fn render_menu_bar(&self, c: Colors, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = div().flex().flex_none().px_1().text_sm().bg(rgb(c.chrome));
        for (i, (title, items)) in MENUS.iter().enumerate() {
            let open = self.open_menu == Some(i);
            let mut label = div()
                .id(("menu", i))
                .relative()
                .px_2()
                .py(px(2.))
                .when(open, |d| d.bg(rgb(c.selected)))
                .when(!open, |d| d.hover(|d| d.bg(rgb(c.hover))))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        let menu = if this.open_menu == Some(i) { None } else { Some(i) };
                        this.set_menu(menu, window, cx);
                    }),
                )
                // Like native menu bars: once a menu is open, hovering another title opens it.
                .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                    if *hovered && this.open_menu.is_some_and(|m| m != i) {
                        this.set_menu(Some(i), window, cx);
                    }
                }))
                .child(*title);
            if open {
                label = label.child(
                    div()
                        .absolute()
                        .top_full()
                        .left_0()
                        .child(deferred(anchored().snap_to_window().child(self.render_menu(items, c, cx)))),
                );
            }
            bar = bar.child(label);
        }
        bar
    }

    fn render_menu(&self, items: &[Item], c: Colors, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div()
            .id("menu-panel")
            .min_w(px(240.))
            .py_1()
            .bg(rgb(c.bg))
            .text_color(rgb(c.text))
            .border_1()
            .border_color(rgb(c.border))
            .shadow_md()
            .occlude()
            // Keep the window-wide "click closes the menu" handler from seeing this click.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        for (n, item) in items.iter().enumerate() {
            panel = panel.child(match *item {
                None => div().h(px(1.)).my_1().bg(rgb(c.border)).into_any_element(),
                Some((label, shortcut, action)) => {
                    let mark = match self.checked(action) {
                        Some(true) => "✓",
                        _ => "",
                    };
                    div()
                        .id(("item", n))
                        .flex()
                        .items_center()
                        .px_2()
                        .py(px(3.))
                        .when(self.menu_hl == Some(n), |d| d.bg(rgb(c.selected)))
                        .hover(|d| d.bg(rgb(c.selected)))
                        .on_click(cx.listener(move |this, _, window, cx| this.run_action(action, window, cx)))
                        .child(div().w(px(20.)).flex_none().child(mark))
                        .child(div().flex_1().pr_6().child(label))
                        .child(div().text_color(rgb(c.dim)).child(shortcut))
                        .into_any_element()
                }
            });
        }
        panel
    }

    fn render_context_menu(&self, pos: Point<Pixels>, size: Size<Pixels>, c: Colors, cx: &mut Context<Self>) -> impl IntoElement {
        // Keep the panel inside the window.
        const W: f32 = 240.;
        let items = self.context_items();
        let h = items.len() as f32 * 25. + 10.;
        let x = pos.x.clamp(px(0.), (size.width - px(W)).max(px(0.)));
        let y = pos.y.clamp(px(0.), (size.height - px(h)).max(px(0.)));
        let mut panel = div()
            .id("context-menu")
            .absolute()
            .left(x)
            .top(y)
            .min_w(px(W))
            .py_1()
            .bg(rgb(c.bg))
            .text_color(rgb(c.text))
            .border_1()
            .border_color(rgb(c.border))
            .shadow_md()
            .occlude()
            // Keep the window-wide "click closes the menu" handler from seeing this click.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        for (n, item) in items.iter().enumerate() {
            panel = panel.child(match *item {
                None => div().h(px(1.)).my_1().bg(rgb(c.border)).into_any_element(),
                Some((label, shortcut, action)) => div()
                    .id(("ctx-item", n))
                    .flex()
                    .items_center()
                    .px_2()
                    .py(px(3.))
                    .when(self.menu_hl == Some(n), |d| d.bg(rgb(c.selected)))
                    .hover(|d| d.bg(rgb(c.selected)))
                    .on_click(cx.listener(move |this, _, window, cx| this.run_action(action, window, cx)))
                    .child(div().flex_1().pr_6().child(label))
                    .child(div().text_color(rgb(c.dim)).child(shortcut))
                    .into_any_element(),
            });
        }
        panel
    }

    fn render_dialog(&self, dialog: Dialog, c: Colors, cx: &mut Context<Self>) -> gpui::AnyElement {
        if dialog == Dialog::Settings {
            return self.render_settings(c, cx).into_any_element();
        }
        let (title, body): (String, String) = match &dialog {
            Dialog::Shortcut => {
                let current = self.shared.hotkey_desc.lock().unwrap().clone();
                let current = if current.is_empty() { "not set".to_string() } else { current };
                let msg = self.shortcut_msg.clone().unwrap_or_else(|| "Press the new key combination now (Esc cancels).".into());
                ("Global Shortcut".into(), format!("Shows or hides the {APP_NAME} window from anywhere.\n\nCurrent: {current}\n\n{msg}"))
            }
            Dialog::Syntax => ("Search Syntax".into(), SYNTAX.into()),
            Dialog::About => (
                format!("About {APP_NAME}"),
                format!(
                    "{APP_NAME} {}\n\nLocate files and folders by name instantly.\n\nIndexes local drives and mounted network shares.",
                    env!("CARGO_PKG_VERSION")
                ),
            ),
            Dialog::LiveUpdates => (
                "Live Updates".into(),
                format!(
                    "{APP_NAME} can keep its index up to date as files change.\n\n\
                     That needs a small root helper that watches the file systems\n\
                     (fanotify); your desktop asks for your password once per login.\n\
                     You can change this later in Tools → Settings….\n\n\
                     Enable live updates?"
                ),
            ),
            Dialog::LiveUpdatesError(e) => (
                "Live Updates".into(),
                format!("Could not start the file system helper:\n\n{e}\n\nLive updates are off."),
            ),
            // render_dialog returns early for this one.
            Dialog::Settings => unreachable!(),
        };
        div()
            .id("dialog-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000055))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(460.))
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .bg(rgb(c.bg))
                    .border_1()
                    .border_color(rgb(c.border))
                    .shadow_lg()
                    .child(div().font_weight(gpui::FontWeight::BOLD).child(title))
                    .child(div()
                        .children(body.lines().map(|l| {
                            div().text_sm().min_h(px(8.)).whitespace_nowrap().child(l.to_string())
                        }))
                        .into_any_element())
                    .child(match dialog {
                        Dialog::LiveUpdates => div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(self.dialog_button("Not now", "dialog-not-now", c, cx, |this, window, cx| {
                                this.set_dialog(None, window, cx);
                                this.set_live_updates(false, window, cx);
                            }))
                            .child(self.dialog_button("Enable", "dialog-enable", c, cx, |this, window, cx| {
                                this.set_dialog(None, window, cx);
                                this.set_live_updates(true, window, cx);
                            })),
                        _ => div().flex().justify_end().child(
                            self.dialog_button("OK", "dialog-ok", c, cx, |this, window, cx| this.set_dialog(None, window, cx)),
                        ),
                    }),
            )
            .into_any_element()
    }

    fn status_text(&mut self) -> String {
        let Some(id) = self.selected_id() else { return String::new() };
        let mut parts = Vec::new();
        let index = self.index();
        let meta = self.meta(id);
        if let Some((len, _)) = meta.filter(|_| !index.is_dir(id)) {
            parts.push(format!("Size: {}", kb(len)));
        }
        if let Some((_, t)) = meta {
            parts.push(format!("Date Modified: {}", local_time(t)));
        }
        parts.push(format!("Path: {}", index.dir_path(id).display()));
        parts.join(", ")
    }
}

/// A fixed-width table column that clips its content.
fn column(width: f32) -> gpui::Div {
    div()
        .w(px(width))
        .flex()
        .flex_none()
        .items_center()
        .px_2()
        .overflow_hidden()
        .whitespace_nowrap()
}

impl Render for SearchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = match self.settings().theme {
            Theme::Light => false,
            Theme::Dark => true,
            Theme::System => matches!(window.appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark),
        };
        let c = if dark { DARK } else { LIGHT };
        if dark != self.dark {
            self.dark = dark;
            self.input.update(cx, |input, cx| {
                input.colors = input_colors(c);
                cx.notify();
            });
            self.excl_input.update(cx, |input, cx| {
                input.colors = input_colors(c);
                cx.notify();
            });
            self.net_input.update(cx, |input, cx| {
                input.colors = input_colors(c);
                cx.notify();
            });
        }

        let title = if self.query.is_empty() { APP_NAME.to_string() } else { format!("{} - {APP_NAME}", self.query) };
        if title != self.title {
            window.set_window_title(&title);
            self.title = title.clone();
        }
        let scanning = self.shared.scan_gen.load(std::sync::atomic::Ordering::Relaxed)
            != self.shared.scan_done.load(std::sync::atomic::Ordering::Relaxed);
        let count = format!(
            "{}{}{} objects",
            self.sort_note.as_deref().map(|n| format!("{n}   ")).unwrap_or_default(),
            if scanning { "Indexing…   " } else { "" },
            group(self.results.len() as u64)
        );
        let status = self.status_text();
        let settings = self.settings();
        let cols = settings.columns;
        let (sort_key, sort_desc) = settings.sort;
        let header = |i: usize, key: SortKey, title: &'static str, cx: &mut Context<Self>| {
            let arrow = match (sort_key == key, sort_desc) {
                (false, _) => "",
                (true, false) => " ▲",
                (true, true) => " ▼",
            };
            let cell = match cols.get(i) {
                Some(&w) => column(w).relative(),
                None => div().flex_1().flex().items_center().px_2().overflow_hidden().whitespace_nowrap(),
            };
            let cell = cell
                .id(("head", i))
                .py_1()
                .border_r_1()
                .border_color(rgb(c.border))
                .hover(|d| d.bg(rgb(c.hover)))
                .child(format!("{title}{arrow}"))
                // Same column again reverses the order; a new column starts ascending.
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_settings(|s| s.sort = (key, s.sort.0 == key && !s.sort.1));
                    this.search(cx);
                }));
            if i >= cols.len() {
                return cell;
            }
            cell.child(
                div()
                    .id(("grip", i))
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(-4.))
                    .w(px(8.))
                    .cursor_col_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            let start_w = this.settings().columns[i];
                            this.drag = Some(Drag::Column { col: i, start_x: ev.position.x, start_w });
                        }),
                    )
                    .on_click(|_, _, cx| cx.stop_propagation()),
            )
        };
        // (track, thumb, thumb hover)
        let (track, thumb, thumb_hover) = if dark { (0x2b2b2b, 0x6b6b6b, 0x8c8c8c) } else { (0xf0f0f0, 0xbdbdbd, 0x9a9a9a) };
        let scrollbar = div()
                .id("scrollbar")
                .relative()
                .flex_none()
                .h_full()
                .w(px(SCROLLBAR_W))
                .bg(rgb(track))
                .border_l_1()
                .border_color(rgb(c.border))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let Some(g) = this.scroll_geometry() else { return };
                        let y = ev.position.y - g.track.origin.y;
                        // On the thumb: drag it from where it was taken. On the track: centre
                        // the thumb there, then drag.
                        let grab = if y >= g.thumb_top && y <= g.thumb_top + g.thumb_h { y - g.thumb_top } else { g.thumb_h / 2. };
                        this.drag = Some(Drag::Thumb { grab });
                        this.drag_thumb(ev.position.y, grab, cx);
                    }),
                )
                .children(self.scroll_geometry().map(|g| {
                    div()
                        .absolute()
                        .left(px(3.))
                        .right(px(3.))
                        .top(g.thumb_top)
                        .h(g.thumb_h)
                        .rounded(px(4.))
                        .bg(rgb(thumb))
                        .hover(|d| d.bg(rgb(thumb_hover)))
                }));

        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    if this.open_menu.is_some() {
                        this.set_menu(None, window, cx);
                    }
                    if this.context_menu.is_some() {
                        this.set_context_menu(None, window, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    // Rows stop their own right-clicks from reaching here.
                    if this.context_menu.is_some() {
                        this.set_context_menu(None, window, cx);
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| match this.drag {
                Some(_) if ev.pressed_button != Some(MouseButton::Left) => this.end_drag(),
                Some(Drag::Column { col, start_x, start_w }) => {
                    let w = (start_w + f32::from(ev.position.x - start_x)).clamp(40., 4000.);
                    // Saved to disk when the drag ends.
                    this.shared.settings.lock().unwrap().columns[col] = w;
                    cx.notify();
                }
                Some(Drag::Thumb { grab }) => this.drag_thumb(ev.position.y, grab, cx),
                None => {}
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.end_drag()))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, _| this.end_drag()))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(c.bg))
            .text_color(rgb(c.text))
            .border_1()
            .border_color(rgb(c.border))
            // GNOME has no server-side decorations, so draw a minimal title bar there.
            .when(matches!(window.window_decorations(), Decorations::Client { .. }), |d| {
                d.child(
                    div()
                        .h(px(30.))
                        .flex()
                        .flex_none()
                        .items_center()
                        .bg(rgb(c.chrome))
                        .on_mouse_down(MouseButton::Left, |e, window, _| {
                            if e.click_count == 2 {
                                window.zoom_window();
                            } else {
                                window.start_window_move();
                            }
                        })
                        .child(div().flex_1().px_3().text_sm().overflow_hidden().whitespace_nowrap().child(title))
                        .child(caption_button("minimize", "─", c.hover, cx.listener(|_, _, window, _| window.minimize_window())))
                        .child(caption_button(
                            "maximize",
                            if window.is_maximized() { "❐" } else { "☐" },
                            c.hover,
                            cx.listener(|_, _, window, _| window.zoom_window()),
                        ))
                        .child(caption_button("close", "✕", 0xe81123, cx.listener(|this, _, window, _| this.hide(window)))),
                )
            })
            .child(self.render_menu_bar(c, cx))
            .child(
                div().p_1().flex_none().child(
                    div()
                        .h(px(26.))
                        .px_2()
                        .flex()
                        .items_center()
                        .border_1()
                        .border_color(rgb(c.input_border))
                        .child(self.input.clone()),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .text_sm()
                    .border_b_1()
                    .border_color(rgb(c.border))
                    // Columns wider than the window are clipped, so the scrollbar keeps its place.
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(header(0, SortKey::Name, "Name", cx))
                            .child(header(1, SortKey::Path, "Path", cx))
                            .child(header(2, SortKey::Size, "Size", cx).justify_end())
                            .child(header(3, SortKey::Date, "Date Modified", cx)),
                    )
                    .child(div().flex_none().w(px(SCROLLBAR_W))),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list(
                            "results",
                            self.results.len(),
                            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                                range.map(|ix| this.render_row(ix, c, cols, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(self.scroll.clone())
                        .flex_1()
                        .min_w_0()
                        .h_full(),
                    )
                    .child(scrollbar),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap_4()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .bg(rgb(c.chrome))
                    .border_t_1()
                    .border_color(rgb(c.border))
                    .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_ellipsis().child(status))
                    .child(div().flex_none().child(count)),
            )
            .when_some(self.context_menu, |d, pos| {
                d.child(self.render_context_menu(pos, window.bounds().size, c, cx))
            })
            .when_some(self.dialog.clone(), |d, dialog| d.child(self.render_dialog(dialog, c, cx)))
            // Last, so the handles sit above the title bar, scrollbar and dialogs.
            .when(
                matches!(window.window_decorations(), Decorations::Client { .. }) && !window.is_maximized(),
                |d| d.children(RESIZE_EDGES.map(resize_handle)),
            )
    }
}

/// Steps to the next/previous non-separator entry of a menu, wrapping around.
fn step_item(items: &[Item], from: Option<usize>, delta: isize) -> Option<usize> {
    let n = items.len() as isize;
    let mut i = from.map_or(if delta > 0 { -1 } else { n }, |i| i as isize);
    loop {
        i = (i + delta).rem_euclid(n);
        if items[i as usize].is_some() {
            return Some(i as usize);
        }
    }
}

/// Applies `size:`/`dm:` filters to search results, reading each candidate's metadata
/// (the name pass already narrowed the list). Returns a status-bar note when there were
/// too many candidates to stat, mirroring [`sort_results`].
fn filter_meta(index: &Index, q: &crate::query::Query, ids: &mut Vec<u32>) -> Option<String> {
    if !q.needs_stats() {
        return None;
    }
    if ids.len() > STAT_SORT_LIMIT {
        return Some("Too many results to filter by size or date; type more to narrow them".into());
    }
    use rayon::prelude::*;
    let kept: Vec<u32> = std::mem::take(ids)
        .into_par_iter()
        .filter(|&id| match std::fs::symlink_metadata(index.path(id)) {
            Ok(md) => q.matches_meta(md.len(), md.modified().ok()),
            // The file vanished between the index and now: it cannot match.
            Err(_) => false,
        })
        .collect();
    *ids = kept;
    None
}

/// Sorts search results (they arrive sorted by name, ascending). Returns a note for the status
/// bar when the sort was not applied.
fn sort_results(index: &Index, ids: &mut Vec<u32>, (key, desc): (SortKey, bool)) -> Option<String> {
    use rayon::prelude::*;
    use std::os::unix::fs::MetadataExt;
    match key {
        SortKey::Name => {}
        SortKey::Path => index.sort_by_path(ids),
        SortKey::Size | SortKey::Date => {
            if ids.len() > STAT_SORT_LIMIT {
                let what = if key == SortKey::Size { "size" } else { "date" };
                return Some(format!("Too many results to sort by {what}; type more to narrow them"));
            }
            // Folders have no size: they sort before all files (after, descending).
            let mut keyed: Vec<(i64, u32)> = ids
                .par_iter()
                .map(|&id| {
                    let md = std::fs::symlink_metadata(index.path(id)).ok();
                    let k = match (key, md) {
                        (_, None) => i64::MIN,
                        (SortKey::Size, _) if index.is_dir(id) => i64::MIN,
                        (SortKey::Size, Some(md)) => md.len() as i64,
                        (_, Some(md)) => md.mtime(),
                    };
                    (k, id)
                })
                .collect();
            // Stable, so equal keys stay in name order.
            keyed.par_sort_by_key(|&(k, _)| k);
            *ids = keyed.into_iter().map(|(_, id)| id).collect();
        }
    }
    if desc {
        ids.reverse();
    }
    None
}

fn input_colors(c: Colors) -> InputColors {
    InputColors { text: rgb(c.text), cursor: rgb(c.text), selection: rgb(c.selected) }
}

fn kb(len: u64) -> String {
    format!("{} KB", group(len.div_ceil(1024)))
}

const RESIZE_EDGES: [ResizeEdge; 8] = [
    ResizeEdge::Top,
    ResizeEdge::Bottom,
    ResizeEdge::Left,
    ResizeEdge::Right,
    ResizeEdge::TopLeft,
    ResizeEdge::TopRight,
    ResizeEdge::BottomLeft,
    ResizeEdge::BottomRight,
];

/// An invisible strip along one window edge (or a square at a corner) that shows the resize
/// cursor and resizes the window; the window draws its own frame, so nothing else does.
fn resize_handle(edge: ResizeEdge) -> gpui::Div {
    use gpui::CursorStyle as C;
    let (e, k) = (px(5.), px(10.)); // edge thickness, corner size
    let d = div().absolute().occlude();
    let (d, cursor) = match edge {
        ResizeEdge::Top => (d.top_0().left(k).right(k).h(e), C::ResizeUpDown),
        ResizeEdge::Bottom => (d.bottom_0().left(k).right(k).h(e), C::ResizeUpDown),
        ResizeEdge::Left => (d.left_0().top(k).bottom(k).w(e), C::ResizeLeftRight),
        ResizeEdge::Right => (d.right_0().top(k).bottom(k).w(e), C::ResizeLeftRight),
        ResizeEdge::TopLeft => (d.top_0().left_0().size(k), C::ResizeUpLeftDownRight),
        ResizeEdge::BottomRight => (d.bottom_0().right_0().size(k), C::ResizeUpLeftDownRight),
        ResizeEdge::TopRight => (d.top_0().right_0().size(k), C::ResizeUpRightDownLeft),
        ResizeEdge::BottomLeft => (d.bottom_0().left_0().size(k), C::ResizeUpRightDownLeft),
    };
    d.cursor(cursor).on_mouse_down(MouseButton::Left, move |_, window, cx| {
        cx.stop_propagation();
        window.start_window_resize(edge);
    })
}

/// 1234567 -> "1,234,567"
fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn local_time(t: i64) -> String {
    // SAFETY: localtime_r only writes into the tm we pass.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&(t as libc::time_t), &mut tm) }.is_null() {
        return String::new();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

/// Runs a command and waits for it (so it gets reaped); callers use a thread.
fn exec(cmd: &str, args: Vec<std::ffi::OsString>) -> bool {
    std::process::Command::new(cmd).args(args).status().is_ok_and(|s| s.success())
}

fn open_path(path: &Path) {
    let path = path.as_os_str().to_owned();
    std::thread::spawn(move || exec("xdg-open", vec![path]));
}

/// Opens the containing folder with the item selected (FileManager1 D-Bus API, supported by
/// Nautilus, Dolphin, Nemo, ...). Falls back to opening the folder.
fn open_location(path: &Path) {
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let items = format!("['{}']", file_uri(&path));
        let shown = exec(
            "gdbus",
            [
                "call", "--session", "--dest", "org.freedesktop.FileManager1",
                "--object-path", "/org/freedesktop/FileManager1",
                "--method", "org.freedesktop.FileManager1.ShowItems", &items, "''",
            ]
            .map(Into::into)
            .to_vec(),
        );
        if !shown && let Some(dir) = path.parent() {
            exec("xdg-open", vec![dir.as_os_str().to_owned()]);
        }
    });
}

/// file:// URI with everything outside the unreserved set percent-encoded (keeps quotes out of
/// the GVariant string literal too).
fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut s = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// Opens the window and runs until Quit (returns true). When the window is closed (tray mode,
/// Alt+F4) the app keeps running and the next toggle opens a new window.
/// Mounts `url` with the desktop's gio and returns the new mount point under
/// $XDG_RUNTIME_DIR/gvfs. gio blocks while the desktop may show a credential prompt;
/// give up after 3 minutes.
fn mount_network(url: &str) -> Result<String, String> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .ok_or_else(|| "XDG_RUNTIME_DIR is not set; cannot find the desktop's mount point.".to_string())?;
    let gvfs = Path::new(&runtime).join("gvfs");
    let entries = |dir: &Path| -> std::collections::HashSet<PathBuf> {
        std::fs::read_dir(dir)
            .map(|d| d.filter_map(|e| e.ok()).map(|e| e.path()).collect())
            .unwrap_or_default()
    };
    let before = entries(&gvfs);
    let err_file = std::env::temp_dir().join(format!(
        "anything-gio-{}-{:?}.err",
        std::process::id(),
        std::time::Instant::now()
    ));
    let mut child = std::process::Command::new("gio")
        .arg("mount")
        .arg(url)
        .stderr(std::process::Stdio::from(
            std::fs::File::create(&err_file).map_err(|e| format!("cannot create the gio log: {e}"))?,
        ))
        .spawn()
        .map_err(|e| format!("cannot run gio: {e} — is it installed?"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    std::fs::remove_file(&err_file).ok();
                    return Err("The desktop did not finish mounting within 3 minutes; was a credential prompt answered?".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(e) => {
                std::fs::remove_file(&err_file).ok();
                return Err(format!("gio: {e}"));
            }
        }
    };
    let err = std::fs::read_to_string(&err_file).unwrap_or_default();
    std::fs::remove_file(&err_file).ok();
    if !status.success() {
        let err = err.trim();
        return Err(if err.is_empty() {
            "The desktop could not mount the share.".into()
        } else {
            err.to_string()
        });
    }
    // The share appears as a new entry in the desktop's gvfs mount directory. If several
    // appeared at once (another app mounted something too), take the first directory.
    for _ in 0..50 {
        let new: Vec<PathBuf> = entries(&gvfs).into_iter().filter(|p| !before.contains(p)).collect();
        if let Some(p) = new.into_iter().find(|p| p.is_dir()) {
            return Ok(p.to_string_lossy().into_owned());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err("The share mounted, but its mount point could not be found.".into())
}

pub fn run(shared: Arc<Shared>, tx: Sender<Msg>, rx: Receiver<Msg>) -> bool {
    let quit = Rc::new(Cell::new(false));
    let (quit2, quit3) = (quit.clone(), quit.clone());
    // One gpui app for the whole process: a new Application per show stalled on Wayland
    // (its first window got no events until something else woke the loop).
    gpui::KEEP_RUNNING_WITHOUT_WINDOWS.store(true, std::sync::atomic::Ordering::Relaxed);
    // Wayland apps cannot place their windows, so a window reopened from the tray would land in
    // the middle of the screen (or on another workspace). Under X11 (XWayland) it reopens where
    // it was, on the current workspace.
    gpui::FORCE_X11.store(true, std::sync::atomic::Ordering::Relaxed);
    Application::new().run(move |cx: &mut App| {
        text_input::bind_keys(cx);
        let (shared2, tx2) = (shared.clone(), tx.clone());
        let open = move |cx: &mut App| open_window(shared.clone(), tx.clone(), quit2.clone(), cx);
        let mut window = Some(open(cx));

        // Messages from the hotkey, tray, toggle socket and indexer.
        cx.spawn(async move |cx| {
            while let Ok(msg) = rx.recv().await {
                let handled = window.and_then(|window| {
                    window
                        .update(cx, |view, window, cx| match &msg {
                            Msg::Toggle(_) => {
                                // Not focused (minimized, behind others, on another workspace):
                                // close it too; below, a new window opens on this workspace.
                                let active = window.is_window_active();
                                view.hide(window);
                                active
                            }
                            Msg::Quit => {
                                view.quit(cx);
                                true
                            }
                            Msg::Rescan => {
                                crate::start_rescan(&view.shared, &view.tx);
                                cx.notify();
                                true
                            }
                            Msg::IndexReady => {
                                view.reload_index(cx);
                                true
                            }
                            Msg::NetDone(err) => {
                                view.net_busy = false;
                                view.net_msg = err.clone();
                                cx.notify();
                                true
                            }
                        })
                        .ok()
                        .filter(|done| *done)
                });
                if handled.is_some() {
                    continue;
                }
                // No window (closed to the tray or by the window manager).
                window = None;
                match msg {
                    Msg::Toggle(token) => {
                        crate::rescan_if_stale(&shared2, &tx2);
                        *gpui::ACTIVATION_TOKEN.lock().unwrap() = token;
                        window = cx.update(|cx| open(cx)).ok();
                    }
                    Msg::Quit => {
                        quit.set(true);
                        cx.update(|cx| cx.quit()).ok();
                    }
                    Msg::Rescan => {
                        crate::start_rescan(&shared2, &tx2);
                    }
                    Msg::IndexReady => {} // a new window loads the current index
                    Msg::NetDone(_) => {} // the next window shows the saved state
                }
            }
        })
        .detach();
    });
    quit3.get()
}

fn caption_button(
    id: &'static str,
    glyph: &'static str,
    hover: u32,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(44.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .hover(move |d| if id == "close" { d.bg(rgb(hover)).text_color(rgb(0xffffff)) } else { d.bg(rgb(hover)) })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click)
        .child(glyph)
}

/// Remembers where the window is, for the next open.
fn save_bounds(shared: &Shared, window: &Window) {
    let b = window.window_bounds().get_bounds();
    let mut s = shared.settings.lock().unwrap();
    s.window = Some([b.origin.x, b.origin.y, b.size.width, b.size.height].map(f32::from));
    s.save();
}

fn open_window(shared: Arc<Shared>, tx: Sender<Msg>, quit2: Rc<Cell<bool>>, cx: &mut App) -> gpui::WindowHandle<SearchView> {
        let bounds = match shared.settings.lock().unwrap().window {
            Some([x, y, w, h]) => Bounds::new(gpui::point(px(x), px(y)), size(px(w), px(h))),
            None => Bounds::centered(None, size(px(1000.), px(620.)), cx),
        };
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            // GNOME's X11 frames misplace the content of a window opened at a given position,
            // so the window draws its own title bar.
            window_decorations: Some(WindowDecorations::Client),
            app_id: Some(crate::APP_ID.into()),
            window_min_size: Some(size(px(400.), px(200.))),
            ..Default::default()
        };
        cx
            .open_window(options, |window, cx| {
                let on_close = shared.clone();
                window.on_window_should_close(cx, move |window, _| {
                    save_bounds(&on_close, window);
                    true
                });
                cx.new(|cx| {
                    let input = cx.new(|cx| TextInput::new(input_colors(LIGHT), cx));
                    let excl_input = cx.new(|cx| TextInput::new(input_colors(LIGHT), cx));
                    let net_input = cx.new(|cx| TextInput::new(input_colors(LIGHT), cx));
                    let on_change = cx.subscribe(&input, |this: &mut SearchView, input, _: &text_input::Changed, cx| {
                        this.query = input.read(cx).text().to_string();
                        this.search(cx);
                        cx.notify();
                    });
                    let mut view = SearchView {
                        shared: shared.clone(),
                        tx: tx.clone(),
                        quit: quit2.clone(),
                        query: String::new(),
                        input: input.clone(),
                        excl_input,
                        net_input,
                        settings_tab: 0,
                        net_msg: None,
                        net_busy: false,
                        shortcut_msg: None,
                        results: Arc::default(),
                        selected: 0,
                        focus: cx.focus_handle(),
                        scroll: UniformListScrollHandle::new(),
                        search_task: None,
                        meta: HashMap::new(),
                        open_menu: None,
                        menu_hl: None,
                        context_menu: None,
                        dialog: None,
                        title: String::new(),
                        dark: false,
                        sort_note: None,
                        drag: None,
                        _subscriptions: vec![
                            cx.observe_window_appearance(window, |_, _, cx| cx.notify()),
                            on_change,
                        ],
                    };
                    window.focus(&input.read(cx).focus_handle);
                    // First run: ask about live updates before the helper is allowed to watch.
                    if shared.first_run.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        view.dialog = Some(Dialog::LiveUpdates);
                    }
                    // Mutter ignores activation of a surface that is not mapped yet; activate again
                    // (with the same token) once frames have been drawn.
                    window.on_next_frame(|window, _| window.on_next_frame(|window, _| window.activate_window()));
                    view.search(cx);
                    view
                })
            })
            .expect("failed to open window")
}
