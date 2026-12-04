//! File icons from the desktop's icon theme (freedesktop icon theme + shared MIME database).
//! The type is guessed from the file extension only, so no file is ever opened.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

static ICONS: LazyLock<Mutex<Icons>> = LazyLock::new(|| Mutex::new(Icons::load()));

/// Icon file for a file or folder name, if the theme has one.
pub fn icon_for(name: &str, is_dir: bool) -> Option<Arc<Path>> {
    ICONS.lock().unwrap().lookup(name, is_dir)
}

struct Icons {
    /// Lowercased extension -> MIME type.
    ext_mime: HashMap<String, String>,
    /// MIME type -> generic icon name, e.g. image/png -> image-x-generic.
    generic: HashMap<String, String>,
    /// Icon name -> best file across the theme and the themes it inherits.
    files: HashMap<String, Arc<Path>>,
    /// Cache keyed by lowercased extension ("/" for folders).
    cache: HashMap<String, Option<Arc<Path>>>,
}

fn data_dirs() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let mut dirs = vec![std::env::var_os("XDG_DATA_HOME").map_or(home.join(".local/share"), PathBuf::from)];
    let system = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    dirs.extend(system.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
    dirs
}

/// Parses mime/globs2 lines like `50:image/png:*.png` (only simple `*.ext` globs).
fn parse_globs(text: &str, into: &mut HashMap<String, String>) {
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut parts = line.split(':');
        let (Some(_weight), Some(mime), Some(glob)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if let Some(ext) = glob.strip_prefix("*.")
            && !ext.contains(['*', '?', '['])
        {
            // The file is sorted by weight, so the first match wins.
            into.entry(ext.to_lowercase()).or_insert_with(|| mime.to_string());
        }
    }
}

/// Lower is better: small bitmaps first (crisp at 16 px), then scalable, then larger sizes.
fn size_rank(dir: &str) -> u8 {
    match dir {
        "16x16@2x" => 0,
        "16x16" => 1,
        "scalable" => 2,
        "24x24@2x" | "24x24" => 3,
        "22x22@2x" | "22x22" => 4,
        "32x32@2x" | "32x32" => 5,
        "48x48" => 6,
        _ => 9,
    }
}

fn current_theme() -> String {
    std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "icon-theme"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().trim_matches('\'').to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Adwaita".into())
}

impl Icons {
    fn load() -> Icons {
        let dirs = data_dirs();
        let mut ext_mime = HashMap::new();
        let mut generic = HashMap::new();
        for dir in &dirs {
            if let Ok(t) = std::fs::read_to_string(dir.join("mime/globs2")) {
                parse_globs(&t, &mut ext_mime);
            }
            if let Ok(t) = std::fs::read_to_string(dir.join("mime/generic-icons")) {
                for (mime, icon) in t.lines().filter_map(|l| l.split_once(':')) {
                    generic.entry(mime.to_string()).or_insert_with(|| icon.to_string());
                }
            }
        }

        // Theme chain: the current theme, what it inherits (breadth first), then the fallbacks.
        let icon_roots: Vec<PathBuf> = std::iter::once(PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".icons"))
            .chain(dirs.iter().map(|d| d.join("icons")))
            .collect();
        let mut chain = vec![current_theme()];
        let mut i = 0;
        while i < chain.len() {
            for root in &icon_roots {
                if let Ok(t) = std::fs::read_to_string(root.join(&chain[i]).join("index.theme"))
                    && let Some(line) = t.lines().find(|l| l.starts_with("Inherits="))
                {
                    for parent in line["Inherits=".len()..].split(',').map(str::trim) {
                        if !parent.is_empty() && !chain.iter().any(|c| c == parent) {
                            chain.push(parent.to_string());
                        }
                    }
                }
            }
            i += 1;
        }
        for fallback in ["Adwaita", "hicolor"] {
            if !chain.iter().any(|c| c == fallback) {
                chain.push(fallback.into());
            }
        }

        let mut files: HashMap<String, Arc<Path>> = HashMap::new();
        for theme in &chain {
            let mut best: HashMap<String, (u8, PathBuf)> = HashMap::new();
            for root in &icon_roots {
                let Ok(sizes) = std::fs::read_dir(root.join(theme)) else { continue };
                for size in sizes.flatten() {
                    let rank = size_rank(&size.file_name().to_string_lossy());
                    for context in ["mimetypes", "places"] {
                        let Ok(icons) = std::fs::read_dir(size.path().join(context)) else { continue };
                        for icon in icons.flatten() {
                            let path = icon.path();
                            let Some(name) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                                continue;
                            };
                            if name.ends_with("-symbolic") {
                                continue;
                            }
                            if best.get(&name).is_none_or(|(r, _)| rank < *r) {
                                best.insert(name, (rank, path));
                            }
                        }
                    }
                }
            }
            for (name, (_, path)) in best {
                files.entry(name).or_insert_with(|| path.into());
            }
        }
        Icons { ext_mime, generic, files, cache: HashMap::new() }
    }

    fn lookup(&mut self, name: &str, is_dir: bool) -> Option<Arc<Path>> {
        let key = if is_dir {
            "/".to_string()
        } else {
            name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
        };
        if let Some(hit) = self.cache.get(&key) {
            return hit.clone();
        }
        let mut candidates = Vec::new();
        if is_dir {
            candidates.push("folder".to_string());
        } else if let Some(mime) = self.ext_mime.get(&key) {
            candidates.push(mime.replace('/', "-"));
            if let Some(g) = self.generic.get(mime) {
                candidates.push(g.clone());
            }
            let media = mime.split('/').next().unwrap_or_default();
            candidates.push(format!("{media}-x-generic"));
        }
        candidates.extend(["text-x-generic".to_string(), "unknown".to_string()]);
        let found = candidates.iter().find_map(|c| self.files.get(c).cloned());
        self.cache.insert(key, found.clone());
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        let mut m = HashMap::new();
        parse_globs("# c\n80:text/html:*.html\n50:text/x-c:*.C:cs\n50:text/x-x:*.[ch]\n10:text/other:*.html\n", &mut m);
        assert_eq!(m.get("html").map(String::as_str), Some("text/html"));
        assert_eq!(m.get("c").map(String::as_str), Some("text/x-c"));
        assert_eq!(m.len(), 2);
    }
}
