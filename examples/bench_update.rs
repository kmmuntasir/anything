//! Throwaway diagnostic: time Index::update_dirs on the real cache — the per-batch fixed
//! cost (resolution + the children pass + order maintenance) that incremental rescans pay
//! on every watcher burst. Run: cargo run --release --example bench_update
//!
//! Uses an unchanged, indexed directory, so the update is a no-op diff: whatever time is
//! measured is the fixed overhead, which is what runs on every burst.

use anything::index::{self, UpdateCtx};
use std::time::Instant;

fn main() {
    let path = anything::cache_path();
    println!("loading {} ...", path.display());
    let t = Instant::now();
    let mut idx = index::Index::load(&path).expect("load index");
    println!("loaded {} entries in {:?}", idx.len(), t.elapsed());

    let (roots, all) = index::mounts();
    println!("{} roots, {} mount points", roots.len(), all.len());

    // A directory that is indexed and (almost certainly) unchanged: the diff finds
    // nothing, so the measured time is resolution + children pass + order work.
    let target = std::path::PathBuf::from("/usr/share");
    let ctx = UpdateCtx { excludes: &[], skip: &all };

    // Warm the dirs map (built lazily on the first update).
    let t = Instant::now();
    let s = idx.update_dirs(&[target.clone()], &ctx);
    println!("first update (builds dirs map): {:?}  stats={s:?}", t.elapsed());

    for i in 0..5 {
        let t = Instant::now();
        let s = idx.update_dirs(&[target.clone()], &ctx);
        println!("update #{}: {:?}  stats={s:?}", i + 1, t.elapsed());
    }

    // A burst of many directories at once (what a busy minute looks like).
    let burst: Vec<_> = roots.iter().take(8).cloned().collect();
    let t = Instant::now();
    let s = idx.update_dirs(&burst, &ctx);
    println!("burst of {} dirs: {:?}  stats={s:?}", burst.len(), t.elapsed(), );

    // Real changes: a new file appears, then goes away (what every live event does).
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    for i in 0..5 {
        let p = home.join(format!("zz-bench-{i}"));
        std::fs::write(&p, b"").unwrap();
        let t = Instant::now();
        let s = idx.update_dirs(&[home.clone()], &ctx);
        let add = t.elapsed();
        std::fs::remove_file(&p).unwrap();
        let t = Instant::now();
        let s2 = idx.update_dirs(&[home.clone()], &ctx);
        println!("add #{i}: {add:?} {s:?} | remove: {:?} {s2:?}", t.elapsed());
    }
}
