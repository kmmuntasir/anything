//! In-memory file name index: one entry per file/dir, names in byte arenas, parents by id.

use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::hash::{Hash, Hasher};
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
    /// Directory entries by (parent id, hash of the name bytes) → candidate ids, for the
    /// O(1) (parent, name) lookups incremental updates need. Roots are not in it (they are
    /// in [`Index::roots`]). `None` until built: a fresh scan fills it as entries push;
    /// a loaded index builds it lazily on the first update. Never persisted — a full
    /// rescan rebuilds everything, and between rescans the churn is small.
    dirs: Option<HashMap<(u32, u64), Vec<u32>>>,
    /// Root entry ids (mount paths), in scan order.
    roots: Vec<u32>,
}

impl Index {
    /// An index being scanned: the directory map starts empty and fills as entries push.
    fn new() -> Index {
        Index {
            dirs: Some(HashMap::new()),
            ..Default::default()
        }
    }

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
        if parent == NO_PARENT {
            self.roots.push(id);
        } else if is_dir {
            if let Some(map) = &mut self.dirs {
                map.entry(dir_key(parent, name)).or_default().push(id);
            }
        }
        id
    }

    /// The entry for `id`, or `None` when the id is out of range.
    ///
    /// The window renders `results` (a list of ids) computed by the last search, while the
    /// index underneath is updated live: an incremental update can dead-mark an id and a
    /// rescan replaces the whole index (reassigning ids) before the re-search that refreshes
    /// `results` completes. A render in that window can therefore name an id that is stale,
    /// so every read below tolerates an out-of-range id instead of panicking.
    fn entry(&self, id: u32) -> Option<&Entry> {
        self.entries.get(id as usize)
    }

    fn name_bytes(&self, id: u32) -> &[u8] {
        match self.entry(id) {
            Some(e) => &self.names[e.name as usize..e.name as usize + e.name_len as usize],
            None => &[],
        }
    }

    fn lower_bytes(&self, id: u32) -> &[u8] {
        match self.entry(id) {
            Some(e) => &self.lower[e.lower as usize..e.lower as usize + e.lower_len as usize],
            None => &[],
        }
    }

    pub fn name(&self, id: u32) -> String {
        display_name(self.name_bytes(id)).into_owned()
    }

    pub fn is_dir(&self, id: u32) -> bool {
        self.entry(id).is_some_and(|e| e.is_dir)
    }

    /// Joins the chain of ancestor names, using `part` to pick raw or lowercased names.
    fn join<'a>(&'a self, id: u32, part: impl Fn(&'a Self, u32) -> &'a [u8]) -> Vec<u8> {
        if self.entry(id).is_none() {
            return Vec::new();
        }
        let mut chain = vec![id];
        let mut cur = id;
        while let Some(e) = self.entry(cur) {
            if e.parent == NO_PARENT {
                break;
            }
            cur = e.parent;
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
        match self.entry(id) {
            Some(e) => self.path(e.parent),
            None => PathBuf::new(),
        }
    }

    /// Parses the query (see [`crate::query`]) and keeps the entries every term accepts,
    /// in name order. A term containing '/' is matched against the full path; `parent:`
    /// against the containing folder; `ext:` against the extension; `-term` excludes.
    /// `size:`/`dm:` filters are not checked here — see [`crate::query::Query::needs_stats`].
    ///
    /// Entries under an excluded path are dropped here too, so a fresh exclusion hides
    /// its rows at once — before the next rebuild has left them out of the index. The
    /// test is the scan's, so what is shown and what would be indexed always agree.
    pub fn search(
        &self,
        query: &str,
        match_case: bool,
        match_path: bool,
        match_word: bool,
        excludes: &[PathBuf],
    ) -> Vec<u32> {
        let q = crate::query::Query::parse(query, match_case, match_path, match_word);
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

    // ---------------------------------------------------------------------------
    // Incremental updates: apply file-system changes for specific directories
    // instead of re-walking everything. Same rules as a fresh scan, same results.
    // ---------------------------------------------------------------------------

    /// Builds the directory map from the entries (loaded indexes defer this until the
    /// first update; a fresh scan fills it incrementally and never pays for this).
    fn ensure_dirs(&mut self) {
        if self.dirs.is_some() {
            return;
        }
        let mut map: HashMap<(u32, u64), Vec<u32>> = HashMap::with_capacity(self.entries.len() / 8 + 16);
        for (id, e) in self.entries.iter().enumerate() {
            if e.is_dir && e.parent != NO_PARENT {
                let name = &self.names[e.name as usize..e.name as usize + e.name_len as usize];
                map.entry(dir_key(e.parent, name)).or_default().push(id as u32);
            }
        }
        self.dirs = Some(map);
    }

    /// The directory entry named `name` under `parent`, if any. Hash collisions are
    /// possible in principle; the raw bytes are verified, so a hit is always exact.
    fn find_dir(&self, parent: u32, name: &[u8]) -> Option<u32> {
        let ids = self.dirs.as_ref()?.get(&dir_key(parent, name))?;
        ids.iter().copied().find(|&id| self.name_bytes(id) == name)
    }

    /// Removes a directory from the map. Call before re-parenting it (to NO_PARENT).
    fn unmap_dir(&mut self, id: u32) {
        // Take the map out: `name_bytes` below needs an immutable borrow of self.
        let Some(mut map) = self.dirs.take() else { return };
        let e = self.entries[id as usize];
        if e.parent != NO_PARENT {
            let key = dir_key(e.parent, self.name_bytes(id));
            if let Some(ids) = map.get_mut(&key) {
                ids.retain(|&x| x != id);
                if ids.is_empty() {
                    map.remove(&key);
                }
            }
        }
        self.dirs = Some(map);
    }

    /// Hides an entry from search by re-parenting it to NO_PARENT: roots are excluded from
    /// `order`, so it leaves the results and `len()` at once. The arena bytes stay until
    /// the next full rescan; the entry itself is inert. Directories leave the dir map.
    fn kill(&mut self, dead: &mut HashSet<u32>, id: u32) {
        if self.entries[id as usize].parent == NO_PARENT {
            return;
        }
        if self.entries[id as usize].is_dir {
            self.unmap_dir(id);
        }
        self.entries[id as usize].parent = NO_PARENT;
        dead.insert(id);
    }

    /// Children of each id in `parents`, in index order. One sequential pass over the
    /// entries reading only the parent field (a few ms for millions of entries).
    fn children_of(&self, parents: &[u32]) -> HashMap<u32, Vec<u32>> {
        let mut out: HashMap<u32, Vec<u32>> = HashMap::new();
        for (id, e) in self.entries.iter().enumerate() {
            let p = e.parent;
            if p != NO_PARENT && parents.iter().any(|&q| q == p) {
                out.entry(p).or_default().push(id as u32);
            }
        }
        out
    }

    /// Resolves an absolute path to its directory entry. `New(parent, from)` means the
    /// path (or its tail) is not in the index yet: the directory at file-system path `from`
    /// should be created under entry `parent`. `Foreign` = the path lies inside a mount
    /// point that is not the chosen root — another file system's business. `Err` = no root
    /// covers the path, or a file sits where a directory belongs: treat as unresolved.
    fn resolve(&self, path: &Path, skip: &HashSet<PathBuf>) -> Result<Resolution, ()> {
        let bytes = path.as_os_str().as_bytes();
        // The deepest root whose mount path is a prefix (dead pseudo-roots from a previous
        // session have plain-component names and never prefix-match an absolute path).
        let mut best: Option<(u32, usize)> = None;
        for &r in &self.roots {
            let rn = self.name_bytes(r);
            // The root "/" matches every absolute path; otherwise the path must equal the
            // root or continue it at a separator ("/home" must not match "/homeextra").
            let boundary = rn.len() == 1 || bytes.len() == rn.len() || bytes.get(rn.len()) == Some(&b'/');
            if bytes.starts_with(rn) && boundary {
                if best.is_none_or(|(_, l)| rn.len() > l) {
                    best = Some((r, rn.len()));
                }
            }
        }
        let (root, rlen) = best.ok_or(())?;
        let rel = &bytes[rlen..];
        let rel = rel.strip_prefix(b"/").unwrap_or(rel);
        let mut cur = root;
        let mut i = 0;
        while i < rel.len() {
            let end = rel[i..].iter().position(|&b| b == b'/').map_or(rel.len(), |p| i + p);
            let comp = &rel[i..end];
            match self.find_dir(cur, comp) {
                Some(id) if self.entries[id as usize].is_dir => cur = id,
                Some(_) => return Err(()),
                None => {
                    // From this component on, everything is new on disk but missing here.
                    let mut from = PathBuf::from(OsStr::from_bytes(&bytes[..rlen]));
                    from.push(OsStr::from_bytes(&rel[..end]));
                    // Never index into another file system: the missing piece lies strictly
                    // inside a mount point that is not the chosen root. (The missing piece
                    // being the mount point itself is fine: it gets an entry, no descent.)
                    let root_bytes = &bytes[..rlen];
                    if skip.iter().any(|m| {
                        let mb = m.as_os_str().as_bytes();
                        from.starts_with(m) && from.as_os_str().as_bytes() != mb && mb != root_bytes
                    }) {
                        return Ok(Resolution::Foreign);
                    }
                    return Ok(Resolution::New(cur, from));
                }
            }
            i = end + 1;
        }
        Ok(Resolution::Found(cur))
    }

    /// Adds a directory that exists on disk but not in the index: its own entry under
    /// `parent`, then everything below it — the same rules a fresh walk applies. A missing
    /// piece that is itself a mount point gets its entry but is not descended into.
    fn add_missing_dir(&mut self, dir: &Path, parent: u32, ctx: &UpdateCtx, stats: &mut UpdateStats) {
        let Some(name) = dir.file_name() else { return };
        // It must still be there: a late event for a directory already removed (and
        // hidden by an earlier batch) must not re-add a dead-end entry.
        let Ok(md) = std::fs::symlink_metadata(dir) else { return };
        if !md.is_dir() {
            return;
        }
        let lower = lowercase(name.as_bytes());
        let id = self.push(parent, name.as_bytes(), &lower, true);
        stats.added += 1;
        if !ctx.skip.contains(dir) {
            self.add_children(dir, id, ctx, stats);
        }
    }

    /// Pushes the entries in `dir` under `parent_id`, recursing into directories that are
    /// not mount points. Excluded paths are skipped and symlinks are not followed (dirent
    /// file types only) — exactly like a fresh walk.
    fn add_children(&mut self, dir: &Path, parent_id: u32, ctx: &UpdateCtx, stats: &mut UpdateStats) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for entry in rd.flatten() {
            let name = entry.file_name();
            let path = dir.join(&name);
            if !ctx.excludes.is_empty() && excluded(&path, ctx.excludes) {
                continue;
            }
            let lower = lowercase(name.as_bytes());
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            let id = self.push(parent_id, name.as_bytes(), &lower, is_dir);
            stats.added += 1;
            if is_dir && !ctx.skip.contains(&path) {
                self.add_children(&path, id, ctx, stats);
            }
        }
    }

    /// Adds one new child of a changed directory (and its subtree, when it is a directory).
    fn add_child(
        &mut self,
        dir: &Path,
        parent: u32,
        name: &[u8],
        is_dir: bool,
        ctx: &UpdateCtx,
        stats: &mut UpdateStats,
    ) {
        let lower = lowercase(name);
        let id = self.push(parent, name, &lower, is_dir);
        stats.added += 1;
        if is_dir {
            let path = dir.join(OsStr::from_bytes(name));
            if !ctx.skip.contains(&path) {
                self.add_children(&path, id, ctx, stats);
            }
        }
    }

    /// Applies file-system changes for the given directories: re-reads each, adds what is
    /// new, hides what is gone, and keeps `order` sorted. This is the incremental half of
    /// a full scan for the directories a watcher reported — cheap enough to run on every
    /// burst, where a full scan would saturate the machine.
    ///
    /// `fallback: true` (or many `unresolved`) means the index may still be stale in ways
    /// this could not repair; a full rescan should follow.
    pub fn update_dirs(&mut self, dirs: &[PathBuf], ctx: &UpdateCtx) -> UpdateStats {
        let mut stats = UpdateStats::default();
        self.ensure_dirs();
        let start = self.entries.len() as u32;
        let mut dead: HashSet<u32> = HashSet::new();

        // 1. Resolve every reported directory, creating subtrees that are new on disk.
        let mut resolved: Vec<(PathBuf, u32)> = Vec::new();
        let mut seen: HashSet<u32> = HashSet::new();
        for path in dirs {
            if excluded(path, ctx.excludes) {
                continue;
            }
            match self.resolve(path, ctx.skip) {
                Ok(Resolution::Found(id)) => {
                    if seen.insert(id) {
                        resolved.push((path.clone(), id));
                    }
                }
                Ok(Resolution::New(parent, from)) => {
                    // A failure inside means the directory is gone or unreadable — the
                    // same blindness a fresh scan has; the parent's diff or the periodic
                    // rescan covers it, so it is not an error.
                    self.add_missing_dir(&from, parent, ctx, &mut stats);
                }
                Ok(Resolution::Foreign) => {} // another file system's business
                Err(()) => stats.unresolved += 1,
            }
        }

        // 2. The existing children of the resolved directories, in one pass.
        let parent_ids: Vec<u32> = resolved.iter().map(|&(_, id)| id).collect();
        let existing = self.children_of(&parent_ids);

        // 3. Diff each directory against the file system.
        let none: Vec<u32> = Vec::new();
        for (path, dir_id) in &resolved {
            // A mount point's contents belong to another file system (indexed under its
            // own root, or not at all): never descend from here.
            if ctx.skip.contains(path) {
                continue;
            }
            let Ok(rd) = std::fs::read_dir(path) else {
                // The directory vanished between the event and this update (a deletion,
                // or an unreadable spot): kill it here; the closure takes the descendants.
                self.kill(&mut dead, *dir_id);
                stats.removed += 1;
                continue;
            };
            let mut fs_kids: HashMap<Box<[u8]>, bool> = HashMap::new();
            for entry in rd.flatten() {
                let name = entry.file_name();
                let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
                fs_kids.insert(name.as_bytes().into(), is_dir);
            }
            let mut idx_kids: HashMap<Box<[u8]>, u32> = HashMap::new();
            for &cid in existing.get(dir_id).unwrap_or(&none) {
                idx_kids.insert(self.name_bytes(cid).into(), cid);
            }
            // New children, and children whose type changed (file ↔ directory): the name
            // is what the index stores, so a same-name replacement needs no action.
            for (name, fs_is_dir) in &fs_kids {
                // Excluded children are not indexed. An entry indexed before the exclusion
                // stays until the rebuild; search hides it either way.
                if !ctx.excludes.is_empty() && excluded(&path.join(OsStr::from_bytes(name)), ctx.excludes) {
                    continue;
                }
                match idx_kids.get(&name[..]) {
                    Some(&cid) => {
                        if self.entries[cid as usize].is_dir != *fs_is_dir {
                            self.kill(&mut dead, cid);
                            stats.removed += 1;
                            self.add_child(path, *dir_id, &name[..], *fs_is_dir, ctx, &mut stats);
                        }
                    }
                    None => self.add_child(path, *dir_id, &name[..], *fs_is_dir, ctx, &mut stats),
                }
            }
            // Children the file system no longer has.
            let to_kill: Vec<u32> = idx_kids
                .iter()
                .filter(|(name, _)| !fs_kids.contains_key(&name[..]))
                .map(|(_, &cid)| cid)
                .collect();
            for cid in to_kill {
                self.kill(&mut dead, cid);
                stats.removed += 1;
            }
        }

        // 4. Killed directories take their descendants with them. A real deletion reports
        //    every child, so this usually finds nothing; the round cap keeps a pathological
        //    case cheap, and a full rescan is the backstop either way.
        let mut rounds = 0;
        while !dead.is_empty() {
            let frontier: Vec<u32> = dead.iter().copied().collect();
            let kids = self.children_of(&frontier);
            let newly: Vec<u32> = kids
                .values()
                .flatten()
                .copied()
                .filter(|&id| self.entries[id as usize].parent != NO_PARENT)
                .collect();
            if newly.is_empty() {
                break;
            }
            if rounds >= 4 || newly.len() > 50_000 {
                stats.fallback = true;
                break;
            }
            for &id in &newly {
                self.kill(&mut dead, id);
                stats.removed += 1;
            }
            rounds += 1;
        }

        // 5. Keep `order` consistent: drop the dead, splice in the new entries.
        let mut new_live: Vec<u32> = (start..self.entries.len() as u32)
            .filter(|&id| self.entries[id as usize].parent != NO_PARENT)
            .collect();
        if dead.is_empty() && new_live.is_empty() {
            return stats;
        }
        // Split the borrows: `cmp` reads entries+lower, order maintenance takes `order`.
        let entries = &self.entries;
        let lower = &self.lower;
        let lb = |id: u32| -> &[u8] {
            let e = &entries[id as usize];
            &lower[e.lower as usize..e.lower as usize + e.lower_len as usize]
        };
        let cmp = |a: u32, b: u32| lb(a).cmp(lb(b)).then(a.cmp(&b));
        if dead.is_empty() && new_live.len() <= 16 {
            // Few additions: insert each at its sorted position (a handful of memmoves).
            new_live.par_sort_unstable_by(|&a, &b| cmp(a, b));
            let mut order = std::mem::take(&mut self.order);
            for &id in &new_live {
                let at = order.binary_search_by(|&o| cmp(o, id)).unwrap_or_else(|e| e);
                order.insert(at, id);
            }
            self.order = order;
            return stats;
        }
        // One merge pass: old order minus dead, spliced with the sorted new ids.
        new_live.par_sort_unstable_by(|&a, &b| cmp(a, b));
        let mut out: Vec<u32> = Vec::with_capacity(self.order.len() + new_live.len());
        let (mut oi, mut ni) = (0, 0);
        while oi < self.order.len() && ni < new_live.len() {
            if cmp(self.order[oi], new_live[ni]) != std::cmp::Ordering::Greater {
                let o = self.order[oi];
                if !dead.contains(&o) {
                    out.push(o);
                }
                oi += 1;
            } else {
                out.push(new_live[ni]);
                ni += 1;
            }
        }
        for &o in &self.order[oi..] {
            if !dead.contains(&o) {
                out.push(o);
            }
        }
        out.extend_from_slice(&new_live[ni..]);
        self.order = out;
        stats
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
        // Roots are needed for incremental updates; dead entries from a previous session
        // (re-parented to NO_PARENT before the save) load as inert pseudo-roots — their
        // names are plain components, never absolute paths, so they can never match.
        let roots = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.parent == NO_PARENT)
            .map(|(i, _)| i as u32)
            .collect();
        Ok(Index {
            entries,
            names,
            lower,
            order,
            dirs: None,
            roots,
        })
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

/// Hash of a name for the directory map (see [`Index::dirs`]). The std default hasher;
/// collisions are possible and handled by verifying the raw bytes on lookup.
fn dir_key(parent: u32, name: &[u8]) -> (u32, u64) {
    let mut h = std::hash::DefaultHasher::new();
    name.hash(&mut h);
    (parent, h.finish())
}

/// What [`Index::resolve`] found for a reported path.
enum Resolution {
    /// The directory is in the index, as this entry.
    Found(u32),
    /// Not in the index: create the directory at this file-system path under this entry.
    New(u32, PathBuf),
    /// The path lies inside a mount point that is not an indexed root — another file
    /// system's business; nothing to do here.
    Foreign,
}

/// Context for [`Index::update_dirs`]: the same rules a fresh scan applies.
pub struct UpdateCtx<'a> {
    /// Excluded paths (prefix match): reported paths under them are skipped, and new
    /// entries under them are not added.
    pub excludes: &'a [PathBuf],
    /// Mount points: walks never cross into another mount, exactly like a fresh scan.
    pub skip: &'a HashSet<PathBuf>,
}

/// What one incremental update did. `fallback` (or a high `unresolved`) tells the caller
/// the index may still be stale in ways it could not repair — a full rescan should follow.
#[derive(Default, Debug)]
pub struct UpdateStats {
    pub added: usize,
    pub removed: usize,
    pub unresolved: usize,
    pub fallback: bool,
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
    let idx = Mutex::new(Index::new());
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

        let r = idx.search("report", false, false, false, &[]);
        assert_eq!(r.len(), 1);
        assert_eq!(idx.path(r[0]), base.join("Alpha/Beta/Report Final.TXT"));
        assert_eq!(idx.dir_path(r[0]), base.join("Alpha/Beta"));
        assert_eq!(idx.name(r[0]), "Report Final.TXT");
        assert!(!idx.is_dir(r[0]));

        assert_eq!(idx.search("FINAL rep", false, false, false, &[]).len(), 1);
        assert_eq!(idx.search("final notes", false, false, false, &[]).len(), 0);
        assert_eq!(idx.search("alpha/ .md", false, false, false, &[]).len(), 1);
        assert_eq!(idx.search("beta/", false, false, false, &[]).len(), 1);
        assert!(idx.search("hidden", false, false, false, &[]).is_empty());
        assert_eq!(idx.search("Report", true, false, false, &[]).len(), 1);
        assert_eq!(idx.search("report", true, false, false, &[]).len(), 0);
        assert_eq!(idx.search("alpha", false, true, false, &[]).len(), 4); // Alpha, Beta, Report, notes.md
        assert_eq!(idx.search("alpha", false, false, false, &[]).len(), 1);

        // A name in a legacy encoding (Latin-1 "café") is shown and found as "café", and
        // its path keeps the original bytes.
        use std::os::unix::ffi::OsStrExt;
        let raw = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
        std::fs::write(base.join("Alpha").join(raw), "x").unwrap();
        let idx = scan_roots(&[base.clone()], &skip, &[]);
        let c = idx.search("CAFÉ", false, false, false, &[]);
        assert_eq!(c.len(), 1);
        assert_eq!(idx.name(c[0]), "café.txt");
        assert_eq!(idx.path(c[0]), base.join("Alpha").join(raw));

        // Results are sorted by name.
        let all: Vec<String> = idx.search("", false, false, false, &[]).iter().map(|&i| idx.name(i)).collect();
        assert_eq!(all, ["Alpha", "Beta", "café.txt", "mnt", "notes.md", "Report Final.TXT"]);

        let file = base.join("index.bin");
        idx.save(&file).unwrap();
        let loaded = Index::load(&file).unwrap();
        assert_eq!(loaded.search("report", false, false, false, &[]).iter().map(|&i| loaded.path(i)).collect::<Vec<_>>(), [base.join("Alpha/Beta/Report Final.TXT")]);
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
        assert!(idx.search("b.txt", false, false, false, &[]).is_empty());
        assert!(idx.search("c.txt", false, false, false, &[]).is_empty());
        assert_eq!(idx.search("a.txt", false, false, false, &[]).len(), 1);

        // A single file can be excluded too.
        let idx = scan_roots(&[base.clone()], &HashSet::new(), &[base.join("keep/a.txt")]);
        assert_eq!(idx.len(), 6);
        assert!(idx.search("a.txt", false, false, false, &[]).is_empty());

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
            let mut v: Vec<String> = idx.search(q, false, false, false, &excl).iter().map(|&i| idx.name(i)).collect();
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
        assert!(idx.search("a.txt", false, false, false, &[base.join("keep/a.txt")]).is_empty());
        // Path terms are filtered too.
        assert!(idx.search(&format!("{}/drop/b.txt", base.display()), false, true, false, &excl).is_empty());

        // The empty query is filtered the same way …
        let names = |ids: &[u32]| -> Vec<String> {
            let mut v: Vec<String> = ids.iter().map(|&i| idx.name(i)).collect();
            v.sort();
            v
        };
        let via_filter = names(&idx.search("", false, false, false, &excl));
        assert_eq!(via_filter, ["a.txt", "d.txt", "deep", "dropx", "keep"]);
        // … and hides exactly what a scan with the exclusion would leave out.
        let scanned = scan_roots(&[base.clone()], &HashSet::new(), &excl);
        let via_scan: Vec<String> = scanned.search("", false, false, false, &[]).iter().map(|&i| scanned.name(i)).collect();
        let mut via_scan = via_scan;
        via_scan.sort();
        assert_eq!(via_filter, via_scan);

        // Excluding the root hides everything.
        assert!(idx.search("", false, false, false, &[base.clone()]).is_empty());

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
            idx.search(q, false, false, false, &[]).iter().map(|&i| idx.name(i)).collect()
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
        assert_eq!(idx.search("gamma data", false, true, false, &[]).len(), 1); // only data.csv is under Gamma

        std::fs::remove_dir_all(&base).unwrap();
    }

    // -----------------------------------------------------------------------
    // Incremental updates
    // -----------------------------------------------------------------------

    fn all_paths(idx: &Index) -> Vec<PathBuf> {
        idx.search("", false, false, false, &[])
            .iter()
            .map(|&i| idx.path(i))
            .collect()
    }

    #[test]
    fn incremental_matches_fresh_scan() {
        // The golden rule: after updating the reported directories, the index must be
        // exactly what a fresh scan of the same tree produces — same entries, same order.
        let base = std::env::temp_dir().join(format!("evl-incr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("Alpha/beta/gamma")).unwrap();
        std::fs::write(base.join("Alpha/beta/gamma/file.md"), "x").unwrap();
        std::fs::write(base.join("Alpha/top.md"), "x").unwrap();
        let skip = HashSet::new();
        let mut idx = scan_roots(&[base.clone()], &skip, &[]);
        let ctx = UpdateCtx { excludes: &[], skip: &skip };

        // Create a file and a whole new subtree; rename within and across directories;
        // delete a file and a subtree.
        std::fs::write(base.join("Alpha/new.txt"), "x").unwrap();
        std::fs::create_dir_all(base.join("Alpha/beta/gamma/delta/epsilon")).unwrap();
        std::fs::write(base.join("Alpha/beta/gamma/delta/epsilon/x.txt"), "x").unwrap();
        std::fs::rename(base.join("Alpha/top.md"), base.join("Alpha/renamed.md")).unwrap();
        std::fs::rename(base.join("Alpha/new.txt"), base.join("Alpha/beta/moved.txt")).unwrap();
        std::fs::remove_file(base.join("Alpha/beta/gamma/file.md")).unwrap();
        std::fs::remove_dir_all(base.join("Alpha/beta/gamma/delta")).unwrap();

        let s = idx.update_dirs(
            &[base.join("Alpha"), base.join("Alpha/beta"), base.join("Alpha/beta/gamma")],
            &ctx,
        );
        assert_eq!(s.unresolved, 0, "{s:?}");
        assert!(!s.fallback);

        let fresh = scan_roots(&[base.clone()], &skip, &[]);
        assert_eq!(all_paths(&idx), all_paths(&fresh));
        assert_eq!(idx.len(), fresh.len());
        // The survivors are findable, the dead are gone.
        assert_eq!(idx.search("moved.txt", false, false, false, &[]).len(), 1);
        assert_eq!(idx.search("renamed.md", false, false, false, &[]).len(), 1);
        assert!(idx.search("file.md", false, false, false, &[]).is_empty());
        assert!(idx.search("delta", false, false, false, &[]).is_empty());
        assert!(idx.search("x.txt", false, false, false, &[]).is_empty());

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn incremental_create_and_delete() {
        let base = std::env::temp_dir().join(format!("evl-incr2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("sub")).unwrap();
        std::fs::write(base.join("a.txt"), "x").unwrap();
        let skip = HashSet::new();
        let mut idx = scan_roots(&[base.clone()], &skip, &[]);
        let ctx = UpdateCtx { excludes: &[], skip: &skip };
        assert_eq!(idx.len(), 2); // sub, a.txt

        std::fs::write(base.join("sub/c.txt"), "x").unwrap();
        idx.update_dirs(&[base.join("sub")], &ctx);
        assert_eq!(idx.len(), 3);
        assert_eq!(idx.search("c.txt", false, false, false, &[]).len(), 1);

        std::fs::remove_file(base.join("a.txt")).unwrap();
        idx.update_dirs(&[base.clone()], &ctx);
        assert_eq!(idx.len(), 2);
        assert!(idx.search("a.txt", false, false, false, &[]).is_empty());

        // A re-created name comes back.
        std::fs::write(base.join("a.txt"), "x").unwrap();
        idx.update_dirs(&[base.clone()], &ctx);
        assert_eq!(idx.len(), 3);
        assert_eq!(idx.search("a.txt", false, false, false, &[]).len(), 1);

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn incremental_type_change() {
        let base = std::env::temp_dir().join(format!("evl-incr3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("thing"), "x").unwrap();
        let skip = HashSet::new();
        let mut idx = scan_roots(&[base.clone()], &skip, &[]);
        let ctx = UpdateCtx { excludes: &[], skip: &skip };

        // File becomes a directory with contents.
        std::fs::remove_file(base.join("thing")).unwrap();
        std::fs::create_dir(base.join("thing")).unwrap();
        std::fs::write(base.join("thing/inner.txt"), "x").unwrap();
        idx.update_dirs(&[base.clone()], &ctx);
        let id = idx.search("thing", false, false, false, &[])[0];
        assert!(idx.is_dir(id));
        assert_eq!(idx.search("inner.txt", false, false, false, &[]).len(), 1);

        // Directory becomes a file again; its old contents are gone.
        std::fs::remove_dir_all(base.join("thing")).unwrap();
        std::fs::write(base.join("thing"), "x").unwrap();
        idx.update_dirs(&[base.clone()], &ctx);
        let id = idx.search("thing", false, false, false, &[])[0];
        assert!(!idx.is_dir(id));
        assert!(idx.search("inner.txt", false, false, false, &[]).is_empty());

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn incremental_excludes() {
        let base = std::env::temp_dir().join(format!("evl-incr4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("keep")).unwrap();
        std::fs::create_dir_all(base.join("drop")).unwrap();
        let skip = HashSet::new();
        let excl = [base.join("drop")];
        let mut idx = scan_roots(&[base.clone()], &skip, &excl);
        let ctx = UpdateCtx { excludes: &excl, skip: &skip };
        // The excluded folder is not indexed at all.
        assert!(idx.search("drop", false, false, false, &[]).is_empty());

        // Changes under the excluded folder are ignored; changes under keep are applied.
        std::fs::write(base.join("drop/x.txt"), "x").unwrap();
        std::fs::create_dir_all(base.join("drop/deep")).unwrap();
        std::fs::write(base.join("keep/y.txt"), "x").unwrap();
        idx.update_dirs(
            &[base.clone(), base.join("drop"), base.join("drop/deep"), base.join("keep")],
            &ctx,
        );
        assert!(idx.search("x.txt", false, false, false, &[]).is_empty());
        assert!(idx.search("deep", false, false, false, &[]).is_empty());
        assert_eq!(idx.search("y.txt", false, false, false, &[]).len(), 1);

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn incremental_mount_skip() {
        // A mount point gets its entry but is never descended into — the incremental
        // update must respect mount boundaries exactly like a fresh walk.
        let base = std::env::temp_dir().join(format!("evl-incr5-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("mnt")).unwrap();
        let skip: HashSet<PathBuf> = [base.join("mnt")].into();
        let mut idx = scan_roots(&[base.clone()], &skip, &[]);
        let ctx = UpdateCtx { excludes: &[], skip: &skip };

        std::fs::create_dir_all(base.join("mnt/inner")).unwrap();
        std::fs::write(base.join("mnt/inner/deep.txt"), "x").unwrap();
        // The mount point itself is reported (something changed below it), and so is its
        // parent; neither may pull the mounted contents into this root.
        idx.update_dirs(&[base.clone(), base.join("mnt"), base.join("mnt/inner")], &ctx);
        assert_eq!(idx.search("mnt", false, false, false, &[]).len(), 1);
        assert!(idx.search("deep.txt", false, false, false, &[]).is_empty());
        assert!(idx.search("inner", false, false, false, &[]).is_empty());

        // A file created directly in the parent still shows up.
        std::fs::write(base.join("top.txt"), "x").unwrap();
        idx.update_dirs(&[base.clone()], &ctx);
        assert_eq!(idx.search("top.txt", false, false, false, &[]).len(), 1);

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn incremental_nonutf8_names() {
        let base = std::env::temp_dir().join(format!("evl-incr6-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("Alpha")).unwrap();
        let skip = HashSet::new();
        let mut idx = scan_roots(&[base.clone()], &skip, &[]);
        let ctx = UpdateCtx { excludes: &[], skip: &skip };

        // A legacy-encoded name (Latin-1 "café") created after the scan.
        use std::os::unix::ffi::OsStrExt;
        let raw = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
        std::fs::write(base.join("Alpha").join(raw), "x").unwrap();
        idx.update_dirs(&[base.join("Alpha")], &ctx);
        let found = idx.search("CAFÉ", false, false, false, &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(idx.path(found[0]), base.join("Alpha").join(raw));

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn incremental_after_load_builds_lazy_map() {
        // A loaded index has no directory map; the first update must build it and then
        // resolve paths through it.
        let base = std::env::temp_dir().join(format!("evl-incr7-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("Alpha/beta")).unwrap();
        std::fs::write(base.join("Alpha/beta/old.txt"), "x").unwrap();
        let skip = HashSet::new();
        let idx = scan_roots(&[base.clone()], &skip, &[]);
        let file = base.join("index.bin");
        idx.save(&file).unwrap();
        let mut idx = Index::load(&file).unwrap();
        let ctx = UpdateCtx { excludes: &[], skip: &skip };

        std::fs::write(base.join("Alpha/beta/new.txt"), "x").unwrap();
        std::fs::remove_file(base.join("Alpha/beta/old.txt")).unwrap();
        let s = idx.update_dirs(&[base.join("Alpha/beta")], &ctx);
        assert_eq!(s.unresolved, 0, "{s:?}");
        assert_eq!(idx.search("new.txt", false, false, false, &[]).len(), 1);
        assert!(idx.search("old.txt", false, false, false, &[]).is_empty());

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn incremental_bulk_and_deep_delete() {
        let base = std::env::temp_dir().join(format!("evl-incr8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("d")).unwrap();
        let skip = HashSet::new();
        let mut idx = scan_roots(&[base.clone()], &skip, &[]);
        let ctx = UpdateCtx { excludes: &[], skip: &skip };

        // More additions than the fast insert path handles: the merge path must keep
        // `order` sorted and complete.
        for i in 0..40 {
            std::fs::write(base.join(format!("d/f{i:03}.txt")), "x").unwrap();
        }
        let s = idx.update_dirs(&[base.join("d")], &ctx);
        assert_eq!(s.added, 40, "{s:?}");
        let names: Vec<String> = idx
            .search("", false, false, false, &[])
            .iter()
            .map(|&i| idx.name(i))
            .collect();
        let mut sorted = names.clone();
        sorted.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
        assert_eq!(names, sorted);

        // A deep subtree deleted as a unit: the closure must take every descendant.
        std::fs::create_dir_all(base.join("deep/a/b/c/d/e")).unwrap();
        std::fs::write(base.join("deep/a/b/c/d/e/f.txt"), "x").unwrap();
        idx.update_dirs(&[base.clone()], &ctx);
        assert_eq!(idx.search("f.txt", false, false, false, &[]).len(), 1);
        // Report every ancestor, like a real `rm -rf` burst does (each deleted directory
        // surfaces as some event's parent).
        std::fs::remove_dir_all(base.join("deep/a")).unwrap();
        let s = idx.update_dirs(
            &[
                base.clone(),
                base.join("deep"),
                base.join("deep/a"),
                base.join("deep/a/b"),
                base.join("deep/a/b/c"),
                base.join("deep/a/b/c/d"),
                base.join("deep/a/b/c/d/e"),
            ],
            &ctx,
        );
        assert!(!s.fallback, "{s:?}");
        assert!(idx.search("f.txt", false, false, false, &[]).is_empty());
        assert!(idx.search("a", false, false, false, &[]).is_empty());
        // The emptied parent stays — it is still on disk.
        assert_eq!(idx.search("deep", false, false, false, &[]).len(), 1);
        // The fresh siblings are untouched.
        assert_eq!(idx.search("f000.txt", false, false, false, &[]).len(), 1);

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn stale_ids_do_not_panic() {
        // The window renders `results` (ids) from the last search while the index is
        // updated live underneath: an incremental update dead-marks ids and a rescan
        // replaces the index (reassigning ids) before the re-search that refreshes
        // `results` completes. A render in that window reads stale ids, so every accessor
        // must tolerate an out-of-range id or a NO_PARENT chain instead of panicking.
        let base = std::env::temp_dir().join(format!("evl-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("Alpha")).unwrap();
        std::fs::write(base.join("Alpha/file.txt"), "x").unwrap();
        let mut idx = scan_roots(std::slice::from_ref(&base), &HashSet::new(), &[]);

        // Out-of-range ids, as a smaller rescan would leave behind.
        let past = idx.entries.len() as u32 + 100;
        for id in [past, u32::MAX, 0xdead_beef] {
            assert_eq!(idx.name(id), "");
            assert!(!idx.is_dir(id));
            assert!(idx.path(id).as_os_str().is_empty());
            assert!(idx.dir_path(id).as_os_str().is_empty());
        }

        // A root's parent is NO_PARENT, the same state a dead-marked entry is left in:
        // dir_path must not walk off the end chasing it.
        let root = idx.roots[0];
        assert!(idx.dir_path(root).as_os_str().is_empty());

        // The real dead-mark path: delete a file, re-read its directory, then read the id.
        let file_id = idx.search("file.txt", false, false, false, &[])[0];
        std::fs::remove_file(base.join("Alpha/file.txt")).unwrap();
        let skip: HashSet<PathBuf> = HashSet::new();
        let ctx = UpdateCtx { excludes: &[], skip: &skip };
        idx.update_dirs(&[base.join("Alpha")], &ctx);
        assert!(idx.search("file.txt", false, false, false, &[]).is_empty());
        // Gone from search, but a render still holding the old id reads it safely: the
        // name bytes persist, the parent chain stops at NO_PARENT, so no path is built.
        let _ = idx.name(file_id);
        let _ = idx.is_dir(file_id);
        let _ = idx.path(file_id);
        assert!(idx.dir_path(file_id).as_os_str().is_empty());

        std::fs::remove_dir_all(&base).unwrap();
    }
}
