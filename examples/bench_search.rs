//! Throwaway diagnostic: time Index::search for short queries against the real cache.
//! Run: cargo run --release --example bench_search

use anything::cache_path;
use anything::index::Index;
use std::time::Instant;

fn main() {
    let path = cache_path();
    println!("loading {} ...", path.display());
    let t = Instant::now();
    let idx = Index::load(&path).expect("load index");
    println!("loaded {} entries in {:?}", idx.len(), t.elapsed());
    println!();

    let queries = ["h", "he", "hel", "hell", "hello", "hello world", "Hello World", "world"];
    // Warm-up run to fault in pages / warm caches.
    for q in &queries {
        let _ = idx.search(q, false, false, false, &[]);
    }
    println!("{:<14} {:>10} {:>12}", "query", "results", "time");
    for q in &queries {
        let mut best = std::time::Duration::MAX;
        let mut n = 0;
        for _ in 0..5 {
            let t = Instant::now();
            let r = idx.search(q, false, false, false, &[]);
            let e = t.elapsed();
            n = r.len();
            if e < best {
                best = e;
            }
        }
        println!("{:<14} {:>10} {:>12?}", q, n, best);
    }
}