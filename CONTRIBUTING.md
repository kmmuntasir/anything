# Contributing to Anything

Thanks for your interest! This guide covers how to report issues, suggest features, and submit code.

## Quick start

```sh
git clone https://github.com/kmmuntasir/anything.git
cd anything
cargo run --release      # run from the source tree
cargo test --release     # run the tests
./install.sh             # install for the current user (~/.local/bin/anything)
```

**Prerequisites:** a Rust toolchain (edition 2024, so Rust 1.85 or newer) and the GPUI build
dependencies:

```sh
sudo apt install pkg-config libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libvulkan-dev libfontconfig1-dev libxcb1-dev
```

Only one instance runs at a time: running `anything` while it is running toggles the window.
Quit the installed tray instance (Ctrl+Q) before running a development build.

## Reporting bugs

Open a [bug report](https://github.com/kmmuntasir/anything/issues/new?template=bug_report.yml).
Include your distribution, desktop environment, display server (Wayland or X11), the Anything
version, and the steps to reproduce.

Security problems go through [SECURITY.md](SECURITY.md), not public issues.

## Suggesting features

Check the [open issues](https://github.com/kmmuntasir/anything/issues) first, then open a
[feature request](https://github.com/kmmuntasir/anything/issues/new?template=feature_request.yml).
Describe the problem you want solved, not only the solution.

## Pull requests

1. Fork the repository and create a branch from `main`.
2. Make your change. Keep one logical change per PR.
3. Run `cargo test --release`; it must pass. CI runs it on every PR.
4. Test the change by hand on Linux and say which desktop and display server you used.
5. Update `README.md` if you change user-facing behavior.
6. Open the PR against `main`.

Maintainers handle versions, `CHANGELOG.md` and releases: every push to `main` with a new
version in `Cargo.toml` publishes a release.

## Project structure

```text
src/
  main.rs          # start-up, tray, single instance, window show/hide
  ui.rs            # search window: menus, result list, columns, sorting
  text_input.rs    # search box text editing
  index.rs         # file-system walk, index, search, on-disk cache
  hotkey.rs        # global shortcut through the XDG GlobalShortcuts portal
  settings.rs      # ~/.config/anything/settings
  autostart.rs     # Start with System
  icons.rs         # file icons from the desktop icon theme
vendor/gpui/       # GPUI 0.2.2 with local patches (marked "anything patch")
vendor/xattr/      # xattr 0.2.3, fixed to build with current libc
scripts/           # .deb build and desktop entry
pages/             # GitHub Pages site (the APT repository is built on gh-pages)
```

See [How it works](README.md#how-it-works) for the design.

### Vendored GPUI

`vendor/gpui` carries small patches, each marked with an `anything patch` comment. If you
change GPUI, mark your change the same way, and keep the existing patches when updating it.

## License

By contributing, you agree that your code is licensed under [GPL-3.0-or-later](LICENSE).
