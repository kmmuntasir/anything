//! User settings, stored as `key=value` lines in ~/.config/anything/settings.

use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Theme {
    System,
    Light,
    Dark,
}

/// Column the results are sorted by.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SortKey {
    Name,
    Path,
    Size,
    Date,
}

impl SortKey {
    const ALL: [(SortKey, &str); 4] =
        [(SortKey::Name, "name"), (SortKey::Path, "path"), (SortKey::Size, "size"), (SortKey::Date, "date")];

    fn id(self) -> &'static str {
        SortKey::ALL.iter().find(|(k, _)| *k == self).map_or("name", |(_, id)| id)
    }
}

/// Default widths of the Name, Path and Size columns; Date Modified takes the rest.
pub const COLUMNS: [f32; 3] = [340., 440., 90.];

#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    /// Global shortcut in XDG portal syntax, e.g. `CTRL+ALT+space`.
    pub hotkey: String,
    pub theme: Theme,
    pub match_case: bool,
    pub match_path: bool,
    /// Match Whole Word: text terms must match at word boundaries.
    pub match_word: bool,
    /// Keep the index up to date as files change, using the root fanotify helper.
    pub live_updates: bool,
    /// Last window bounds (x, y, width, height in logical pixels), restored on open.
    pub window: Option<[f32; 4]>,
    /// Widths of the Name, Path and Size columns, in logical pixels.
    pub columns: [f32; 3],
    /// Sort column, and whether the order is descending.
    pub sort: (SortKey, bool),
    /// Paths hidden from the index, together with everything under them. Stored as text,
    /// so a path that is not valid UTF-8 does not survive a reload.
    pub excludes: Vec<PathBuf>,
    /// Network folders the user added, as (smb://… or ftp://… URL, local mount point).
    /// The desktop (gio/gvfs) mounts the share; Anything indexes the mount point.
    pub network: Vec<(String, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            hotkey: crate::hotkey::DEFAULT.into(),
            theme: Theme::System, match_case: false, match_path: false, match_word: false, live_updates: true, window: None, columns: COLUMNS, sort: (SortKey::Name, false), excludes: Vec::new(), network: Vec::new() }
    }
}

fn path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
        .join("anything/settings")
}

impl Settings {
    /// Unknown keys and bad values are ignored, keeping the defaults.
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
            match (key.trim(), value.trim()) {
                ("theme", "system") => s.theme = Theme::System,
                ("theme", "light") => s.theme = Theme::Light,
                ("theme", "dark") => s.theme = Theme::Dark,
                ("match_case", v) => s.match_case = v == "true",
                ("match_path", v) => s.match_path = v == "true",
                ("match_word", v) => s.match_word = v == "true",
                ("live_updates", v) => s.live_updates = v == "true",
                // One `excludes=` line per path; repeated lines accumulate.
                ("excludes", v) => {
                    let p = PathBuf::from(v);
                    if !v.is_empty() && !s.excludes.contains(&p) {
                        s.excludes.push(p);
                    }
                }
                // One `network=<url>|<mount point>` line per entry.
                ("network", v) => {
                    let (url, mount) = v.split_once('|').unwrap_or((v, ""));
                    if !url.is_empty() && !s.network.iter().any(|(u, _)| u == url) {
                        s.network.push((url.into(), mount.into()));
                    }
                }
                ("window", v) => {
                    let n: Vec<f32> = v.split(',').filter_map(|n| n.trim().parse().ok()).collect();
                    s.window = <[f32; 4]>::try_from(n).ok().filter(|w| w[2] > 0. && w[3] > 0.);
                }
                ("columns", v) => {
                    let n: Vec<f32> = v.split(',').filter_map(|n| n.trim().parse().ok()).collect();
                    if let Ok(c) = <[f32; 3]>::try_from(n) {
                        s.columns = c.map(|w| w.clamp(40., 4000.));
                    }
                }
                ("sort", v) => {
                    let (key, dir) = v.split_once(',').unwrap_or((v, "asc"));
                    if let Some((k, _)) = SortKey::ALL.iter().find(|(_, id)| *id == key) {
                        s.sort = (*k, dir == "desc");
                    }
                }
                ("hotkey", v) if crate::hotkey::Hotkey::parse(v).is_some() => s.hotkey = v.into(),
                _ => {}
            }
        }
        s
    }

    pub fn serialize(&self) -> String {
        let theme = match self.theme {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        };
        let window = self.window.map(|[x, y, w, h]| format!("window={x},{y},{w},{h}\n")).unwrap_or_default();
        let [c0, c1, c2] = self.columns;
        let (key, desc) = self.sort;
        let excludes: String =
            self.excludes.iter().map(|e| format!("excludes={}\n", e.display())).collect();
        let network: String = self
            .network
            .iter()
            .map(|(url, mount)| format!("network={url}|{mount}\n"))
            .collect();
        format!(
            "hotkey={}\ntheme={theme}\nmatch_case={}\nmatch_path={}\nmatch_word={}\nlive_updates={}\ncolumns={c0},{c1},{c2}\nsort={},{}\n{window}{excludes}{network}",
            self.hotkey,
            self.match_case,
            self.match_path,
            self.match_word,
            self.live_updates,
            key.id(),
            if desc { "desc" } else { "asc" }
        )
    }

    /// True when no settings file exists yet, i.e. this is the first run.
    pub fn exists() -> bool {
        path().exists()
    }

    pub fn load() -> Settings {
        std::fs::read_to_string(path()).map(|t| Settings::parse(&t)).unwrap_or_default()
    }

    pub fn save(&self) {
        let path = path();
        let result = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|_| std::fs::write(&path, self.serialize()));
        if let Err(e) = result {
            eprintln!("could not save settings to {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = Settings {
            hotkey: "LOGO+F5".into(),
            theme: Theme::Dark,
            match_case: true,
            match_path: false,
            match_word: true,
            live_updates: false,
            window: Some([10., -20.5, 1000., 620.]),
            columns: [200., 300.5, 80.],
            sort: (SortKey::Date, true),
            excludes: vec![PathBuf::from("/home/x/Downloads"), PathBuf::from("/snap")],
            network: vec![("smb://server/music".into(), "/run/user/1000/gvfs/smb-share:server=server,share=music".into())],
        };
        assert_eq!(Settings::parse(&s.serialize()), s);
        assert_eq!(Settings::parse("theme=purple\ngarbage\n"), Settings::default());
        assert!(Settings::default().live_updates);
        // Repeated `excludes=` lines accumulate; duplicates and empties are dropped.
        let s = Settings::parse("excludes=/a\nexcludes=/b\nexcludes=/a\nexcludes=\n");
        assert_eq!(s.excludes, [PathBuf::from("/a"), PathBuf::from("/b")]);
        // Repeated `network=` lines accumulate; the same URL twice is dropped.
        let s = Settings::parse("network=smb://a/x|/m/a\nnetwork=smb://b/y|/m/b\nnetwork=smb://a/x|/other\nnetwork=|/none\n");
        assert_eq!(
            s.network,
            [
                ("smb://a/x".to_string(), "/m/a".to_string()),
                ("smb://b/y".to_string(), "/m/b".to_string()),
            ]
        );
    }
}
