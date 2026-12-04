//! "Start with system": the XDG autostart entry. The package installs one in
//! /etc/xdg/autostart (on by default); a user turns it off with an entry of the same name in
//! ~/.config/autostart that says `Hidden=true`, which overrides the system one.

use std::path::PathBuf;

const FILE: &str = "autostart/io.github.kmmuntasir.Anything.desktop";

fn user_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
        .join(FILE)
}

fn system_exists() -> bool {
    let dirs = std::env::var("XDG_CONFIG_DIRS").ok().filter(|d| !d.is_empty());
    dirs.as_deref().unwrap_or("/etc/xdg").split(':').any(|d| PathBuf::from(d).join(FILE).exists())
}

/// A user entry decides alone; without one, the system entry does.
fn is_on(user_entry: Option<&str>, system_exists: bool) -> bool {
    match user_entry {
        Some(text) => !text.lines().any(|l| l.trim().replace(' ', "") == "Hidden=true"),
        None => system_exists,
    }
}

pub fn enabled() -> bool {
    is_on(std::fs::read_to_string(user_path()).ok().as_deref(), system_exists())
}

pub fn set(on: bool) {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or("anything".into());
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=Anything\nExec={exe} --background\n\
         Icon=io.github.kmmuntasir.Anything\nTerminal=false\nHidden={on_not}\n",
        on_not = !on
    );
    let path = user_path();
    let result = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&path, text));
    if let Err(e) = result {
        eprintln!("could not write {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::is_on;

    #[test]
    fn user_entry_overrides_system() {
        assert!(is_on(None, true));
        assert!(!is_on(None, false));
        assert!(!is_on(Some("[Desktop Entry]\nHidden=true\n"), true));
        assert!(is_on(Some("[Desktop Entry]\nHidden=false\n"), false));
    }
}
