//! Throwaway diagnostic: time a full index rescan (walk + build + save), the same work
//! start_rescan does every 10 minutes and whenever the window is shown with a stale index.
//! Run: cargo run --release --example bench_scan

use anything::index;
use std::time::Instant;

fn main() {
    let t = Instant::now();
    let idx = index::scan(&[], &[]);
    let scan = t.elapsed();
    println!("SCAN: {} objects, walk+build {:?}", idx.len(), scan);

    let t2 = Instant::now();
    idx.save(std::path::Path::new("/tmp/anything-scan-test.mdb")).unwrap();
    let save = t2.elapsed();
    println!("SAVE: {:?} -> /tmp/anything-scan-test.mdb", save);
    std::fs::remove_file("/tmp/anything-scan-test.mdb").ok();

    // Search while "the machine just did a scan" — warm cache, idle pool, like the app after IndexReady.
    let t3 = Instant::now();
    let r = idx.search("hel", false, false, false, &[]);
    println!("SEARCH 'hel' right after: {} results in {:?}", r.len(), t3.elapsed());
}