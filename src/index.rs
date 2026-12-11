//! In-memory file name index: one entry per file/dir, names in byte arenas, parents by id.

use rayon::prelude::*;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const NO_PARENT: u32 = u32::MAX;
const MAGIC: &[u8] = b"EVLIDX02";
const ENTRY_BYTES: usize = 17;

/// File systems that get indexed. `fuseblk` is how ntfs-3g mounts NTFS; the network types
/// are indexed once the share is mounted (fstab, a file manager's "Connect to Server",
/// sshfs) — Anything does not speak SMB/FTP itself.
const FS_TYPES: &[&str] = &[
    "ext2", "ext3", "ext4", "ntfs", "ntfs3", "fuseblk", "vfat", "msdos", "exfat", "btrfs", "xfs",
    "f2fs", "cifs", "nfs", "nfs4", "9p", "fuse.sshfs",
];

#[derive(Clone, Copy)]
struct Entry {
    parent: u32,
    name: u32,
    lower: u32,
    name_len: u16,
    lower_len: u16,
    is_dir: bool,
}

#[derive(Default)]
pub struct Index {
    entries: Vec<Entry>,
    /// Raw name bytes (exact, may be non-UTF-8). Roots hold their full mount path.
    names: Vec<u8>,
    /// Lowercased UTF-8 names, used for matching.
    lower: Vec<u8>,
    /// Non-root ids sorted by lowercased name, so search results come out sorted.
    order: Vec<u32>,
}

impl Index {
    pub fn len(&self) -> usize {
        self.order.len()
    }

    fn push(&mut self, parent: u32, name: &[u8], lower: &[u8], is_dir: bool) -> u32 {
        let id = self.entries.len() as u32;
        self.entries.push(Entry {
            parent,
            name: self.names.len() as u32,
            lower: self.lower.len() as u32,
            name_len: name.len() as u16,
            lower_len: lower.len() as u16,
            is_dir,
        });
        self.names.extend_from_slice(name);
        self.lower.extend_from_slice(lower);
        id
    }

    fn name_bytes(&self, id: u32) -> &[u8] {
        let e = &self.entries[id as usize];
        &self.names[e.name as usize..e.name as usize + e.name_len as usize]
    }

    fn lower_bytes(&self, id: u32) -> &[u8] {
        let e = &self.entries[id as usize];
        &self.lower[e.lower as usize..e.lower as usize + e.lower_len as usize]
    }

    pub fn name(&self, id: u32) -> String {
        display_name(self.name_bytes(id)).into_owned()
    }

    pub fn is_dir(&self, id: u32) -> bool {
        self.entries[id as usize].is_dir
    }

    /// Joins the chain of ancestor names, using `part` to pick raw or lowercased names.
    fn join<'a>(&'a self, id: u32, part: impl Fn(&'a Self, u32) -> &'a [u8]) -> Vec<u8> {
        let mut chain = vec![id];
        let mut cur = id;
        while self.entries[cur as usize].parent != NO_PARENT {
            cur = self.entries[cur as usize].parent;
            chain.push(cur);
        }
        let mut out = Vec::with_capacity(128);
        for &c in chain.iter().rev() {
            if !out.is_empty() && out.last() != Some(&b'/') {
                out.push(b'/');
            }
            out.extend_from_slice(part(self, c));
        }
        out
    }

    pub fn path(&self, id: u32) -> PathBuf {
        PathBuf::from(OsStr::from_bytes(&self.join(id, Self::name_bytes)))
    }

    /// Path of the folder containing `id`.
    pub fn dir_path(&self, id: u32) -> PathBuf {
        self.path(self.entries[id as usize].parent)
    }

    /// Parses the query (see [`crate::query`]) and keeps the entries every term accepts,
    /// in name order. A term containing '/' is matched against the full path; `parent:`
    /// against the containing folder; `ext:` against the extension; `-term` excludes.
    ///
    /// Entries under an excluded path are dropped here too, so a fresh exclusion hides
    /// its rows at once — before the next rebuild has left them out of the index. The
    /// test is the scan's, so what is shown and what would be indexed always agree.
    pub fn search(&self, query: &str, match_case: bool, match_path: bool, excludes: &[PathBuf]) -> Vec<u32> {
        let q = crate::query::Query::parse(query, match_case, match_path);
        let part: fn(&Self, u32) -> &[u8] = if match_case { Self::name_bytes } else { Self::lower_bytes };
        let hidden = |this: &Self, id: u32| !excludes.is_empty() && excluded(&this.path(id), excludes);
        if q.is_empty() {
            return if excludes.is_empty() {
                self.order.clone()
            } else {
                self.order.par_iter().copied().filter(|&id| !hidden(self, id)).collect()
            };
        }
        self.order
            .par_iter()
            .copied()
            .filter(|&id| {
                if hidden(self, id) {
                    return false;
                }
                let n = part(self, id);
                if q.needs_path {
                    let p = self.join(id, part);
                    q.matches(n, Some(&p))
                } else {
                    q.matches(n, None)
                }
            })
            .collect()
    }

    /// Sorts results by full path (folder, then name), ignoring case.
    pub fn sort_by_path(&self, ids: &mut [u32]) {
        ids.par_sort_by_cached_key(|&id| self.join(id, Self::lower_bytes));
    }

    /// Writes the index to `path` (via a temp file + rename, so a crash never leaves half a file).
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut b = Vec::with_capacity(16 * self.entries.len() + self.names.len() + self.lower.len());
        b.extend_from_slice(MAGIC);
        for n in [self.entries.len(), self.names.len(), self.lower.len(), self.order.len()] {
            b.extend_from_slice(&(n as u64).to_le_bytes());
        }
        for e in &self.entries {
            for v in [e.parent, e.name, e.lower] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            b.extend_from_slice(&e.name_len.to_le_bytes());
            b.extend_from_slice(&e.lower_len.to_le_bytes());
            b.push(e.is_dir as u8);
        }
        b.extend_from_slice(&self.names);
        b.extend_from_slice(&self.lower);
        for v in &self.order {
            b.extend_from_slice(&v.to_le_bytes());
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, b)?;
        std::fs::rename(tmp, path)
    }

    /// Reads an index written by `save`. Any truncated or inconsistent file is rejected.
    pub fn load(path: &Path) -> io::Result<Index> {
        let data = std::fs::read(path)?;
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "corrupt index cache");
        let mut pos: usize = 0;
        let mut take = |n: usize| -> io::Result<&[u8]> {
            let s = data.get(pos..pos.checked_add(n).ok_or_else(bad)?).ok_or_else(bad)?;
            pos += n;
            Ok(s)
        };
        if take(MAGIC.len())? != MAGIC {
            return Err(bad());
        }
        let mut lens = [0usize; 4];
        for l in &mut lens {
            *l = usize::try_from(u64::from_le_bytes(take(8)?.try_into().unwrap())).map_err(|_| bad())?;
        }
        let [n_entries, n_names, n_lower, n_order] = lens;
        let u32_at = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        let u16_at = |b: &[u8], i: usize| u16::from_le_bytes(b[i..i + 2].try_into().unwrap());
        let raw = take(n_entries.checked_mul(ENTRY_BYTES).ok_or_else(bad)?)?;
        let entries: Vec<Entry> = raw
            .chunks_exact(ENTRY_BYTES)
            .map(|c| Entry {
                parent: u32_at(c, 0),
                name: u32_at(c, 4),
                lower: u32_at(c, 8),
                name_len: u16_at(c, 12),
                lower_len: u16_at(c, 14),
                is_dir: c[16] != 0,
            })
            .collect();
        let names = take(n_names)?.to_vec();
        let lower = take(n_lower)?.to_vec();
        let order: Vec<u32> = take(n_order.checked_mul(4).ok_or_else(bad)?)?
            .chunks_exact(4)
            .map(|c| u32_at(c, 0))
            .collect();
        let ok = entries.iter().all(|e| {
            (e.parent == NO_PARENT || (e.parent as usize) < n_entries)
                && e.name as usize + e.name_len as usize <= n_names
                && e.lower as usize + e.lower_len as usize <= n_lower
        }) && order.iter().all(|&i| (i as usize) < n_entries && entries[i as usize].parent != NO_PARENT);
        if !ok {
            return Err(bad());
        }
        Ok(Index { entries, names, lower, order })
    }

    fn finish(mut self) -> Self {
        let mut order: Vec<u32> = (0..self.entries.len() as u32)
            .filter(|&i| self.entries[i as usize].parent != NO_PARENT)
            .collect();
        order.par_sort_unstable_by(|&a, &b| {
            self.lower_bytes(a).cmp(self.lower_bytes(b)).then(a.cmp(&b))
        });
        self.order = order;
        self.entries.shrink_to_fit();
        self.names.shrink_to_fit();
        self.lower.shrink_to_fit();
        self
    }
}

/// Decodes the octal escapes (`\040` = space) used in /proc/self/mountinfo.
fn unescape(s: &str) -> PathBuf {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            out.push((b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    PathBuf::from(OsStr::from_bytes(&out))
}

/// Returns (mount points to index, every mount point). Walks never cross into another mount;
/// each indexed mount is walked from its own root instead.
pub fn mounts() -> (Vec<PathBuf>, HashSet<PathBuf>) {
    let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let mut roots = Vec::new();
    let mut all = HashSet::new();
    let mut seen = HashSet::new();
    for line in info.lines() {
        let f: Vec<&str> = line.split(' ').collect();
        let Some(sep) = f.iter().position(|&x| x == "-") else { continue };
        if f.len() < 5 || sep + 1 >= f.len() {
            continue;
        }
        let mount_point = unescape(f[4]);
        all.insert(mount_point.clone());
        // Same device + same subtree mounted twice (bind mounts) is indexed once.
        if FS_TYPES.contains(&f[sep + 1]) && seen.insert((f[2], f[3])) {
            roots.push(mount_point);
        }
    }
    (roots, all)
}

/// A file name for display. Linux names are bytes; bytes that are not valid UTF-8 (names
/// written in a legacy encoding, e.g. on old FAT or NTFS drives) are read as Latin-1, so
/// `caf\xE9` shows as "café" instead of "caf�". The path itself keeps the raw bytes.
pub fn display_name(name: &[u8]) -> std::borrow::Cow<'_, str> {
    if let Ok(s) = std::str::from_utf8(name) {
        return s.into();
    }
    let mut out = String::with_capacity(name.len() + 8);
    for chunk in name.utf8_chunks() {
        out.push_str(chunk.valid());
        out.extend(chunk.invalid().iter().map(|&b| char::from(b)));
    }
    out.into()
}

/// The text searched without Match Case: the display name, lowercased, so what is shown is
/// what can be found. (Match Case still compares the raw bytes.)
fn lowercase(name: &[u8]) -> Vec<u8> {
    display_name(name).to_lowercase().into_bytes()
}

/// True when `path` is an excluded path or lies under one.
fn excluded(path: &Path, excludes: &[PathBuf]) -> bool {
    excludes.iter().any(|e| path.starts_with(e))
}

fn walk<'s>(
    s: &rayon::Scope<'s>,
    idx: &'s Mutex<Index>,
    skip: &'s HashSet<PathBuf>,
    excludes: &'s [PathBuf],
    dir: PathBuf,
    id: u32,
) {
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    // file_type() comes from the dirent, no extra stat on ext4/NTFS/FAT. Symlinks are not followed.
    let items: Vec<_> = rd
        .flatten()
        .map(|e| {
            let name = e.file_name();
            let lower = lowercase(name.as_bytes());
            let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
            // An excluded entry is not indexed, and its subtree is not walked. The join is
            // only needed when there is something to exclude.
            let keep = excludes.is_empty() || !excluded(&dir.join(&name), excludes);
            (name, lower, is_dir, keep)
        })
        .collect();
    let ids: Vec<Option<u32>> = {
        let mut idx = idx.lock().unwrap();
        items
            .iter()
            .map(|(n, l, d, keep)| keep.then(|| idx.push(id, n.as_bytes(), l, *d)))
            .collect()
    };
    for ((name, _, is_dir, _), child) in items.into_iter().zip(ids) {
        let Some(child) = child else { continue }; // excluded
        if is_dir {
            let path = dir.join(name);
            if !skip.contains(&path) {
                s.spawn(move |s| walk(s, idx, skip, excludes, path, child));
            }
        }
    }
}

pub fn scan_roots(roots: &[PathBuf], skip: &HashSet<PathBuf>, excludes: &[PathBuf]) -> Index {
    let idx = Mutex::new(Index::default());
    rayon::scope(|s| {
        for root in roots {
            if excluded(root, excludes) {
                continue;
            }
            // The root's lowercased name keeps the mount path, so case-insensitive path
            // terms can match from the start of the path.
            let name = root.as_os_str().as_bytes();
            let lower = lowercase(name);
            let id = idx.lock().unwrap().push(NO_PARENT, name, &lower, true);
            let (idx, path) = (&idx, root.clone());
            s.spawn(move |s| walk(s, idx, skip, excludes, path, id));
        }
    });
    idx.into_inner().unwrap().finish()
}

/// Full scan of every mounted ext*/NTFS/FAT/exFAT (and a few more) file system, the
/// extra network-folder paths the user added (Settings → network), minus the excluded
/// paths. A net path already covered by a mount root is not scanned twice.
pub fn scan(excludes: &[PathBuf], net: &[PathBuf]) -> Index {
    let (mut roots, all) = mounts();
    for p in net {
        if !p.is_dir() || roots.iter().any(|r| p.starts_with(r) || r.starts_with(p)) {
            continue;
        }
        roots.push(p.clone());
    }
    scan_roots(&roots, &all, excludes)
}

/// File systems that are network shares when mounted by the OS (kernel cifs/nfs/…).
const NETWORK_TYPES: &[&str] = &["cifs", "nfs", "nfs4", "9p", "fuse.sshfs"];

/// The mounted network shares, as (source, mount point) — e.g. ("//server/share",
/// "/mnt/share"). Shown in Settings → Network Folders; all of them are indexed,
/// because their file systems are in FS_TYPES.
pub fn network_mounts() -> Vec<(String, PathBuf)> {
    let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let mut out = Vec::new();
    for line in info.lines() {
        let f: Vec<&str> = line.split(' ').collect();
        let Some(sep) = f.iter().position(|&x| x == "-") else { continue };
        if f.len() < sep + 3 {
            continue;
        }
        if NETWORK_TYPES.contains(&f[sep + 1]) {
            out.push((f[sep + 2].to_string(), unescape(f[4])));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_and_search() {
        let base = std::env::temp_dir().join(format!("evl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("Alpha/Beta")).unwrap();
        std::fs::create_dir_all(base.join("mnt")).unwrap();
        std::fs::write(base.join("Alpha/Beta/Report Final.TXT"), "x").unwrap();
        std::fs::write(base.join("Alpha/notes.md"), "x").unwrap();
        std::fs::write(base.join("mnt/hidden.txt"), "x").unwrap();

        let skip: HashSet<PathBuf> = [base.join("mnt")].into();
        let idx = scan_roots(&[base.clone()], &skip, &[]);
        // Alpha, Beta, Report Final.TXT, notes.md, mnt (not descended).
        assert_eq!(idx.len(), 5);

        let r = idx.search("report", false, false, &[]);
        assert_eq!(r.len(), 1);
        assert_eq!(idx.path(r[0]), base.join("Alpha/Beta/Report Final.TXT"));
        assert_eq!(idx.dir_path(r[0]), base.join("Alpha/Beta"));
        assert_eq!(idx.name(r[0]), "Report Final.TXT");
        assert!(!idx.is_dir(r[0]));

        assert_eq!(idx.search("FINAL rep", false, false, &[]).len(), 1);
        assert_eq!(idx.search("final notes", false, false, &[]).len(), 0);
        assert_eq!(idx.search("alpha/ .md", false, false, &[]).len(), 1);
        assert_eq!(idx.search("beta/", false, false, &[]).len(), 1);
        assert!(idx.search("hidden", false, false, &[]).is_empty());
        assert_eq!(idx.search("Report", true, false, &[]).len(), 1);
        assert_eq!(idx.search("report", true, false, &[]).len(), 0);
        assert_eq!(idx.search("alpha", false, true, &[]).len(), 4); // Alpha, Beta, Report, notes.md
        assert_eq!(idx.search("alpha", false, false, &[]).len(), 1);

        // A name in a legacy encoding (Latin-1 "café") is shown and found as "café", and
        // its path keeps the original bytes.
        use std::os::unix::ffi::OsStrExt;
        let raw = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
        std::fs::write(base.join("Alpha").join(raw), "x").unwrap();
        let idx = scan_roots(&[base.clone()], &skip, &[]);
        let c = idx.search("CAFÉ", false, false, &[]);
        assert_eq!(c.len(), 1);
        assert_eq!(idx.name(c[0]), "café.txt");
        assert_eq!(idx.path(c[0]), base.join("Alpha").join(raw));

        // Results are sorted by name.
        let all: Vec<String> = idx.search("", false, false, &[]).iter().map(|&i| idx.name(i)).collect();
        assert_eq!(all, ["Alpha", "Beta", "café.txt", "mnt", "notes.md", "Report Final.TXT"]);

        let file = base.join("index.bin");
        idx.save(&file).unwrap();
        let loaded = Index::load(&file).unwrap();
        assert_eq!(loaded.search("report", false, false, &[]).iter().map(|&i| loaded.path(i)).collect::<Vec<_>>(), [base.join("Alpha/Beta/Report Final.TXT")]);
        assert_eq!(loaded.len(), idx.len());
        let data = std::fs::read(&file).unwrap();
        std::fs::write(&file, &data[..data.len() - 3]).unwrap();
        assert!(Index::load(&file).is_err());

        assert_eq!(unescape(r"/media/a\040b"), PathBuf::from("/media/a b"));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn excludes_hide_paths() {
        let base = std::env::temp_dir().join(format!("evl-excl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("keep/deep")).unwrap();
        std::fs::create_dir_all(base.join("drop/sub")).unwrap();
        std::fs::write(base.join("keep/a.txt"), "x").unwrap();
        std::fs::write(base.join("drop/b.txt"), "x").unwrap();
        std::fs::write(base.join("drop/sub/c.txt"), "x").unwrap();

        // An excluded folder takes its whole subtree with it.
        let idx = scan_roots(&[base.clone()], &HashSet::new(), &[base.join("drop")]);
        // keep, deep, a.txt (the root itself is not counted).
        assert_eq!(idx.len(), 3);
        assert!(idx.search("b.txt", false, false, &[]).is_empty());
        assert!(idx.search("c.txt", false, false, &[]).is_empty());
        assert_eq!(idx.search("a.txt", false, false, &[]).len(), 1);

        // A single file can be excluded too.
        let idx = scan_roots(&[base.clone()], &HashSet::new(), &[base.join("keep/a.txt")]);
        assert_eq!(idx.len(), 6);
        assert!(idx.search("a.txt", false, false, &[]).is_empty());

        // Excluding a root skips it entirely.
        let idx = scan_roots(&[base.clone()], &HashSet::new(), &[base.clone()]);
        assert_eq!(idx.len(), 0);

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn search_filters_excludes() {
        let base = std::env::temp_dir().join(format!("evl-sfex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("keep/deep")).unwrap();
        std::fs::create_dir_all(base.join("drop/sub")).unwrap();
        std::fs::create_dir_all(base.join("dropx")).unwrap();
        std::fs::write(base.join("keep/a.txt"), "x").unwrap();
        std::fs::write(base.join("drop/b.txt"), "x").unwrap();
        std::fs::write(base.join("drop/sub/c.txt"), "x").unwrap();
        std::fs::write(base.join("dropx/d.txt"), "x").unwrap();

        // Everything is indexed; the exclusion applies to the search results only, the way
        // it does right after the user excludes a folder — before the next rebuild.
        let idx = scan_roots(&[base.clone()], &HashSet::new(), &[]);
        let excl = [base.join("drop")];
        let found = |q: &str| -> Vec<String> {
            let mut v: Vec<String> = idx.search(q, false, false, &excl).iter().map(|&i| idx.name(i)).collect();
            v.sort();
            v
        };

        // The folder itself and its whole subtree disappear; "dropx" (a different folder
        // whose name merely contains the needle) stays.
        assert_eq!(found("drop"), ["dropx"]);
        assert!(found("b.txt").is_empty());
        assert!(found("c.txt").is_empty());
        // Neighbours are unaffected.
        assert_eq!(found("txt"), ["a.txt", "d.txt"]);
        // A single file can be excluded like a folder.
        assert!(idx.search("a.txt", false, false, &[base.join("keep/a.txt")]).is_empty());
        // Path terms are filtered too.
        assert!(idx.search(&format!("{}/drop/b.txt", base.display()), false, true, &excl).is_empty());

        // The empty query is filtered the same way …
        let names = |ids: &[u32]| -> Vec<String> {
            let mut v: Vec<String> = ids.iter().map(|&i| idx.name(i)).collect();
            v.sort();
            v
        };
        let via_filter = names(&idx.search("", false, false, &excl));
        assert_eq!(via_filter, ["a.txt", "d.txt", "deep", "dropx", "keep"]);
        // … and hides exactly what a scan with the exclusion would leave out.
        let scanned = scan_roots(&[base.clone()], &HashSet::new(), &excl);
        let via_scan: Vec<String> = scanned.search("", false, false, &[]).iter().map(|&i| scanned.name(i)).collect();
        let mut via_scan = via_scan;
        via_scan.sort();
        assert_eq!(via_filter, via_scan);

        // Excluding the root hides everything.
        assert!(idx.search("", false, false, &[base.clone()]).is_empty());

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn query_syntax() {
        let base = std::env::temp_dir().join(format!("evl-query-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("Alpha/Beta")).unwrap();
        std::fs::create_dir_all(base.join("Gamma")).unwrap();
        std::fs::write(base.join("Alpha/Beta/Report Final.TXT"), "x").unwrap();
        std::fs::write(base.join("Alpha/notes.md"), "x").unwrap();
        std::fs::write(base.join("Alpha/readme.txt"), "x").unwrap();
        std::fs::write(base.join("Gamma/data.csv"), "x").unwrap();
        let idx = scan_roots(&[base.clone()], &HashSet::new(), &[]);
        // Alpha, Beta, Report Final.TXT, notes.md, readme.txt, Gamma, data.csv.
        assert_eq!(idx.len(), 7);

        let names = |q: &str| -> Vec<String> {
            idx.search(q, false, false, &[]).iter().map(|&i| idx.name(i)).collect()
        };

        // A path term narrows to a folder and its subfolders (the Everything example).
        assert_eq!(names(&format!("{}/Alpha/ Report", base.display())), ["Report Final.TXT"]);
        // parent: matches the containing folder's path. Without the trailing slash, folders
        // whose path contains the needle match too; with it, only entries below the folder.
        assert_eq!(names(&format!("parent:{}/Alpha", base.display())), ["Beta", "notes.md", "readme.txt", "Report Final.TXT"]);
        assert_eq!(names(&format!("parent:{}/Alpha/", base.display())), ["Report Final.TXT"]);

        // ext: filter, with alternatives (results come in name order).
        assert_eq!(names("ext:txt"), ["readme.txt", "Report Final.TXT"]);
        assert_eq!(names("ext:txt|md|csv"), ["data.csv", "notes.md", "readme.txt", "Report Final.TXT"]);
        // Negation excludes; a lone negation keeps everything else.
        assert_eq!(names("-beta").len(), 6);
        assert!(!names("-beta").contains(&"Beta".to_string()));
        assert!(!names("-ext:txt").contains(&"Report Final.TXT".to_string()));

        // Quoted phrases and wildcards.
        assert_eq!(names("\"report final\""), ["Report Final.TXT"]);
        assert_eq!(names("*.csv"), ["data.csv"]);
        assert_eq!(names("?otes.md"), ["notes.md"]); // wildcards match the whole name

        // Match Path still sends plain terms against the full path.
        assert_eq!(idx.search("gamma data", false, true, &[]).len(), 1); // only data.csv is under Gamma

        std::fs::remove_dir_all(&base).unwrap();
    }
}
