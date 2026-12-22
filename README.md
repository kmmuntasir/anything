<p align="center"><img src="assets/logo.svg" width="160" alt="Anything logo"></p>

# Anything

[![Release](https://img.shields.io/github/v/release/kmmuntasir/anything)](https://github.com/kmmuntasir/anything/releases/latest)
[![Release workflow](https://github.com/kmmuntasir/anything/actions/workflows/release.yml/badge.svg)](https://github.com/kmmuntasir/anything/actions/workflows/release.yml)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue.svg)](LICENSE)

An instant file-name search for Ubuntu, inspired by voidtools Everything: it sits in the system
tray, opens with a global shortcut, and finds files and folders by name as you type. It is written in Rust with
[GPUI](https://www.gpui.rs/).

<p align="center">
  <img src="assets/screenshots/search-results.png" alt="Anything showing search results in dark mode" width="800">
</p>

<p align="center">
  <img src="assets/screenshots/view-menu.png" alt="The View menu with System, Light and Dark themes" width="49%">
  <img src="assets/screenshots/desktop.jpg" alt="Anything snapped to half of a 1920×1080 desktop" width="49%">
</p>

## Install

### From the APT repository (Ubuntu, Debian, Linux Mint; amd64)

One-time setup:

```sh
curl -fsSL https://kmmuntasir.github.io/anything/anything-archive-keyring.gpg \
  | sudo gpg --dearmor -o /usr/share/keyrings/anything-archive-keyring.gpg
echo "deb [arch=amd64 signed-by=/usr/share/keyrings/anything-archive-keyring.gpg] https://kmmuntasir.github.io/anything stable main" \
  | sudo tee /etc/apt/sources.list.d/anything.list
sudo apt update
```

Install, then start **Anything** from the app menu (it also starts in the tray at every login; turn that off in **Tools → Start with System**):

```sh
sudo apt install anything
```

Upgrade with `sudo apt update && sudo apt upgrade`. Uninstall:

```sh
sudo apt remove anything
sudo rm /etc/apt/sources.list.d/anything.list /usr/share/keyrings/anything-archive-keyring.gpg
```

The `.deb` is also attached to each [GitHub release](https://github.com/kmmuntasir/anything/releases).

### From the AUR (Arch Linux, Manjaro, EndeavourOS; x86_64)

The [`anything-bin`](https://aur.archlinux.org/packages/anything-bin) package repackages the
release `.deb`. Install it with an AUR helper:

```sh
yay -S anything-bin
```

### From source (current user only)

```sh
./install.sh             # build, install ~/.local/bin/anything, autostart at login, start now
./install.sh --uninstall # remove it again
```

Requirements: a Rust toolchain, plus the usual GPUI build dependencies (`libxkbcommon-dev`,
`libwayland-dev`, `libvulkan-dev`, `libfontconfig1-dev`, `libxcb1-dev`).

The first time it starts, GNOME asks you to confirm the global shortcut
(**Ctrl+Alt+Space** by default). Change it in **Tools → Global Shortcut…** or in GNOME
Settings (Apps → Anything).

The tray icon needs a StatusNotifier host. On Ubuntu that is the "Ubuntu AppIndicators"
extension:

```sh
gnome-extensions enable ubuntu-appindicators@ubuntu.com
```

## Use

| Key / action                | Effect                                            |
| --------------------------- | ------------------------------------------------- |
| Ctrl+Alt+Space              | Show the window (empty search) or hide it         |
| Alt+F / E / V / S / T / H   | Open a menu; arrows and Enter work inside it      |
| Type                        | Search as you type                                |
| Left / Right, Home / End, Ctrl+Left / Right | Move the cursor (add Shift to select) |
| Ctrl+A, Ctrl+C / X / V, Ctrl+Z / Y | Select all, copy, cut, paste, undo, redo in the search box |
| Mouse drag, double-click, triple-click in the box | Select text, a word, all text |
| `foo bar`                   | Names containing both `foo` and `bar`             |
| `"foo bar"`                 | A quoted phrase, spaces included                  |
| `music/ flac`               | A term with `/` is matched against the full path  |
| `parent:Music/ flac`        | Only under folders whose path contains `Music/`   |
| `ext:mp3\|ogg`              | Only `.mp3` and `.ogg` files                      |
| `size:>10mb`                | Only files larger than 10mb (also `<1gb`, `1gb..2gb`, exact `100b`; 1024-based) |
| `dm:today`                  | Modified today (also `this-week`, `>2024-01-01`, `2024-01-01..2024-06-30`) |
| `-draft`                    | Exclude names containing `draft`                  |
| `*.rs`, `?ook`              | `*` any text, `?` one character (whole name)      |
| Up / Down / PgUp / PgDn     | Move the selection                                |
| Enter or double-click row   | Open the item                                     |
| Ctrl+Enter or double-click path | Open the containing folder with the item selected |
| Right-click a row           | Its context menu (Open, Open Containing Folder, Copy Name, Copy Full Path, Exclude Folder) |
| Ctrl+Shift+C                | Copy the full path                                |
| Ctrl+I / Ctrl+U / Ctrl+W    | Toggle Match Case / Match Path / Match Whole Word |
| Esc or ✕                    | Hide the window (Anything stays in the tray)      |
| F5                          | Rescan now                                        |
| Ctrl+Q                      | Quit (also in the tray menu)                      |
| Click a column header       | Sort by it; click again to reverse                |
| Drag a header's right edge  | Resize the column                                 |
| Drag a window edge or corner | Resize the window                                |

Running `anything` while it is already running toggles the window, so you can also
bind that command to a key in any desktop that has no GlobalShortcuts portal.

## Settings

Chosen from the menus and saved in `~/.config/anything/settings`:

- **View → System / Light / Dark Theme.** System follows the desktop's dark-style setting.
- **Search → Match Case, Match Path, Match Whole Word.** Match Whole Word keeps `cat` from matching `concatenate`.
- **Tools → Global Shortcut…**: press the new key combination. It needs Ctrl, Alt or Super,
  or a function key alone. On GNOME the change takes effect at once. On other desktops,
  change it in the desktop's keyboard settings.
- **Tools → Start with System**: start in the tray at login. On by default.
- **Tools → Settings…**: one dialog for three things.
  - **Live Updates**: keeps the index current as files change, using a small helper that
    watches the file system through the kernel's fanotify interface. On by default, but it
    asks once for your administrator password per login session (through polkit). The
    helper is installed with the .deb package; `./install.sh` does not install it. Turn it
    off to fall back to the rebuild-only freshness below.
  - **Excluded Folders**: folders the index skips, with everything under them. A folder
    disappears from results as soon as you exclude it; the next rebuild leaves it out of the
    index for good. Add one here, or with Exclude Folder on a row's context menu; remove one
    with ✕.
  - **Network Folders**: shares the desktop mounts for Anything. Add a `smb://server/share`,
    `ftp://host/…` or `sftp://host/…` address and the desktop (gio/gvfs) mounts it — the
    password prompt is the desktop's, Anything never sees it — and the share is indexed like
    a local drive. Shares mounted by the system (fstab, a file manager's "Connect to Server")
    are listed and indexed automatically.

The window size and position, column widths and sort order are remembered there too.

File icons come from your desktop icon theme, chosen by file extension.

## How it works

- **Index**: every mounted ext2/3/4, NTFS (`ntfs3` or `ntfs-3g`/`fuseblk`), FAT, exFAT,
  btrfs, xfs and f2fs file system, and mounted network shares (CIFS/SMB, NFS, 9p, sshfs),
  is walked in parallel. Only names, parents and the file/folder flag are stored; size and
  date are read lazily for visible rows. About 2 million entries search in under 10 ms.
  Excluded folders (Tools → Settings… → Excluded Folders) and everything under them are hidden
  from results at once and skipped by the next rebuild.
- **Freshness**: the index is saved to `~/.cache/anything/index.bin` so it is
  available right after login. With Live Updates on, a small root helper (installed by the
  .deb, started through polkit with one password per login session) watches the file
  system with the kernel's fanotify interface; a moment after files change, Anything
  rebuilds the index in the background. Without it, the index is rebuilt at start-up,
  every 10 minutes while Anything runs, whenever the window is shown and the index is more
  than 2 minutes old, and on F5. Either way, a missed or dropped fanotify event is
  corrected by the next periodic rebuild.
- **Global shortcut**: Wayland does not let apps grab keys, so the shortcut is requested from
  the XDG GlobalShortcuts portal. Each key press comes with an XDG activation token, which
  lets the window take focus despite GNOME's focus-stealing prevention.
- **Window placement**: Wayland apps cannot place their own windows, so the window runs
  through XWayland (X11). Hiding closes it; the next show opens a new window at the saved
  position, on the current workspace.
- **Open location**: uses the `org.freedesktop.FileManager1.ShowItems` D-Bus call (Nautilus,
  Dolphin, Nemo, ...), falling back to opening the folder with `xdg-open`.

## Vendored crates

- `vendor/gpui`: GPUI 0.2.2 with small patches (search for `anything patch`): activate a
  window with an activation token supplied by the app (Wayland and X11), keep the event loop
  running when the last window closes, force the X11 backend, and keep an X11 window at the
  requested position.
- `vendor/xattr`: xattr 0.2.3 (a GPUI dependency) fixed to build with current `libc`
  (`ENOATTR` is `ENODATA` on Linux).

## Known limits

- The window uses XWayland, so text may look slightly soft with fractional scaling unless
  GNOME's `xwayland-native-scaling` experimental feature is on.

- Without a token (e.g. the plain `anything` command run from a terminal), GNOME
  Wayland may only flash "Anything is ready" instead of raising the window.
- Sorting by Size or Date Modified, and the `size:`/`dm:` filters, read every result from
  disk, so they only run for up to 100,000 results; type more to narrow them down.
- File names that are not valid UTF-8 are shown as if they were Latin-1 (the usual legacy
  encoding on old FAT and NTFS drives); names in other legacy encodings look garbled, but
  open and copy correctly.

## Work in progress: live updates and the typing freeze

> **Remove this section when the work is finished** (before merging this branch into `main`).

Branch `wip/live-updates-freeze`. Goal: live updates apply only the changed directories
instead of full rescans, and typing never freezes the window.

Done (tests green, live updates confirmed working in the GUI):

- `anything-watch` rejected every fanotify event: it expected metadata version 1, the kernel
  sends 3. Every event turned into a full rescan, back to back, which froze the UI. It now
  uses `libc::FANOTIFY_METADATA_VERSION`.
- Mount fds were opened `O_PATH`, and `open_by_handle_at` rejects those with `EBADF`, so no
  directory resolved. They are opened `O_RDONLY` now.
- Changes that landed during a full scan were lost when the new index was swapped in. They
  are recorded in `Shared.scan_dirs` and replayed on the new index (`src/app.rs`).
- `ANYTHING_WATCH_DEBUG=1` logs the helper's batches, each update with how long it held the
  index lock, and each search with its duration.

Open: typing still freezes for 8–13 s right after launch. Sampling the UI thread showed it
waiting on a lock (`futex_do_wait`), plus shorter waits on the NTFS (FUSE) drives
(`request_wait_answer`). `update_dirs` alone takes 3–33 ms on 2.8M entries
(`cargo run --release --example bench_update`). Main suspect: searches are not cancelled
when the query changes, so they pile up on the rayon pool. A live update sorts on the same
pool (`src/index.rs` `update_dirs`) while it holds the index lock, and every render waits
for that lock. Second fix to make: the size/date column reads files on the UI thread
(`meta()` in `src/ui.rs`).

To reproduce, run from the repo:

```sh
mkdir -p .work
scripts/sample-ui-thread.sh 600 > .work/main-samples.log &
ANYTHING_WATCH=target/release/anything-watch ANYTHING_WATCH_DEBUG=1 target/release/anything 2>&1 | tee .work/app-run.log
```

Then type right after launch and compare the `index locked` and `search` times in the log
with the stalls in `.work/main-samples.log`. The sampler writes one line every ~20 ms: time,
PID, thread state, kernel wait channel.

Also remove `scripts/sample-ui-thread.sh` with this section. Then: README live-updates section, CHANGELOG, version bump and release (see `AGENTS.md`).

## Contributing

Bug reports, ideas and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md), and
please follow the [Code of Conduct](CODE_OF_CONDUCT.md). Report security problems as described
in [SECURITY.md](SECURITY.md).

## License

[GPL-3.0-or-later](LICENSE). The vendored crates keep their own licenses (GPUI: Apache-2.0;
xattr: MIT or Apache-2.0). `src/text_input.rs` is adapted from GPUI's `examples/input.rs`
(Apache-2.0).
