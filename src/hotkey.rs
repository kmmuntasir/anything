//! The global shortcut: conversion between gpui keystrokes, the XDG portal trigger syntax
//! (`CTRL+ALT+space`), GNOME accelerators (`<Control><Alt>space`), and display labels.

use std::process::Command;

pub const DEFAULT: &str = "CTRL+ALT+space";
const DESCRIPTION: &str = "Show or hide the Anything search window";

#[derive(Clone, Debug, PartialEq)]
pub struct Hotkey {
    ctrl: bool,
    alt: bool,
    shift: bool,
    logo: bool,
    /// xkb keysym name, e.g. `space`, `f`, `F5`, `grave`.
    key: String,
}

/// gpui key name -> xkb keysym name, for keys whose names differ.
fn keysym(key: &str) -> Option<String> {
    let named = match key {
        "space" => "space",
        "enter" => "Return",
        "tab" => "Tab",
        "backspace" => "BackSpace",
        "delete" => "Delete",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" => "Page_Up",
        "pagedown" => "Page_Down",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        "`" => "grave",
        "-" => "minus",
        "=" => "equal",
        "[" => "bracketleft",
        "]" => "bracketright",
        "\\" => "backslash",
        ";" => "semicolon",
        "'" => "apostrophe",
        "," => "comma",
        "." => "period",
        "/" => "slash",
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.into());
    }
    if let Some(n) = key.strip_prefix('f').filter(|n| n.parse::<u8>().is_ok_and(|n| (1..=24).contains(&n))) {
        return Some(format!("F{n}"));
    }
    (key.len() == 1 && key.chars().all(|c| c.is_ascii_alphanumeric())).then(|| key.to_string())
}

impl Hotkey {
    /// A keystroke usable as a global shortcut: needs Ctrl, Alt or Super, unless it is a
    /// function key.
    pub fn from_keystroke(k: &gpui::Keystroke) -> Option<Hotkey> {
        let m = &k.modifiers;
        let key = keysym(&k.key)?;
        let fkey = key.starts_with('F') && key.len() > 1;
        if !(m.control || m.alt || m.platform || fkey) {
            return None;
        }
        Some(Hotkey { ctrl: m.control, alt: m.alt, shift: m.shift, logo: m.platform, key })
    }

    /// Parses the portal syntax, e.g. `CTRL+ALT+space`.
    pub fn parse(s: &str) -> Option<Hotkey> {
        let mut h = Hotkey { ctrl: false, alt: false, shift: false, logo: false, key: String::new() };
        for part in s.split('+') {
            match part {
                "CTRL" => h.ctrl = true,
                "ALT" => h.alt = true,
                "SHIFT" => h.shift = true,
                "LOGO" => h.logo = true,
                key if h.key.is_empty() && !key.is_empty() => h.key = key.into(),
                _ => return None,
            }
        }
        (!h.key.is_empty()).then_some(h)
    }

    fn mods(&self) -> impl Iterator<Item = usize> + '_ {
        [self.ctrl, self.alt, self.shift, self.logo].into_iter().enumerate().filter(|(_, on)| *on).map(|(i, _)| i)
    }

    pub fn portal(&self) -> String {
        let names = ["CTRL", "ALT", "SHIFT", "LOGO"];
        self.mods().map(|i| names[i]).chain([self.key.as_str()]).collect::<Vec<_>>().join("+")
    }

    pub fn gnome(&self) -> String {
        let names = ["<Control>", "<Alt>", "<Shift>", "<Super>"];
        self.mods().map(|i| names[i]).chain([self.key.as_str()]).collect()
    }

    pub fn label(&self) -> String {
        let names = ["Ctrl", "Alt", "Shift", "Super"];
        let mut key = self.key.clone();
        if let Some(first) = key.get_mut(0..1) {
            first.make_ascii_uppercase();
        }
        self.mods().map(|i| names[i].to_string()).chain([key]).collect::<Vec<_>>().join("+")
    }
}

fn run(cmd: &str, args: &[&str]) -> Result<(), String> {
    let out = Command::new(cmd).args(args).output().map_err(|e| format!("{cmd}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Changes the binding the way GNOME Settings does: store it in GNOME's global-shortcuts
/// settings, then ask xdg-desktop-portal-gnome to re-grab it. Takes effect immediately.
pub fn apply_gnome(app_id: &str, h: &Hotkey) -> Result<(), String> {
    // Accelerators are plain ASCII keysym names, so they are safe inside the GVariant text.
    let value = format!(
        "[('toggle', {{'shortcuts': <['{}']>, 'description': <'{DESCRIPTION}'>}})]",
        h.gnome()
    );
    let schema = format!(
        "org.gnome.settings-daemon.global-shortcuts.application:/org/gnome/settings-daemon/global-shortcuts/{app_id}/"
    );
    run("gsettings", &["set", &schema, "shortcuts", &value])?;
    run(
        "gdbus",
        &[
            "call", "--session", "--dest", "org.freedesktop.impl.portal.desktop.gnome",
            "--object-path", "/org/gnome/globalshortcuts",
            "--method", "org.gnome.GlobalShortcutsRebind.RebindShortcuts", app_id, &value,
        ],
    )
}

pub fn description() -> &'static str {
    DESCRIPTION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions() {
        let h = Hotkey::parse(DEFAULT).unwrap();
        assert_eq!(h.portal(), "CTRL+ALT+space");
        assert_eq!(h.gnome(), "<Control><Alt>space");
        assert_eq!(h.label(), "Ctrl+Alt+Space");
        assert!(Hotkey::parse("CTRL+").is_none());
        assert!(Hotkey::parse("CTRL+a+b").is_none());

        let ks = |s: &str| Hotkey::from_keystroke(&gpui::Keystroke::parse(s).unwrap());
        assert_eq!(ks("ctrl-shift-f").unwrap().gnome(), "<Control><Shift>f");
        assert_eq!(ks("super-`").unwrap().portal(), "LOGO+grave");
        assert_eq!(ks("f9").unwrap().label(), "F9");
        assert!(ks("a").is_none()); // a plain letter would break typing everywhere
        assert!(ks("shift-a").is_none());
    }
}
