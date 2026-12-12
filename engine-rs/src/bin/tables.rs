//! Rank-table cost at record-scale frontier widths (stage M1-A, task B).
//!
//! Usage: `cargo run --release --bin tables -- [WIDTH ...]` (default 24 26 28).
//!
//! A sweep at `n` vertices per side builds the width-`n` main table and the
//! width-`n - 1` elided one, so each row reports both and their sum. `a(27)`
//! needs width 28, `a(22)` width 23. The counts are asserted against the
//! Motzkin closed form, which is the same free integrity check the sweep uses.
//!
//! `heap` is exact (every table field is a `Vec` of a `Copy` type);
//! `RSS delta` is the process's resident growth across the build, which also
//! catches allocator slack.

use std::time::Instant;

use engine_rs::motzkin::motzkin;
use engine_rs::rank::MAX_TABLE_WIDTH;
use engine_rs::{HalfTables, Indexer};

fn rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| v.split_whitespace().next()?.parse().ok())
        })
        .unwrap_or(0)
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn main() {
    let widths: Vec<usize> = {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.is_empty() {
            vec![24, 26, 28]
        } else {
            args.iter()
                .map(|a| a.parse().expect("width must be an integer"))
                .collect()
        }
    };

    println!(
        "{:>5}  {:>9}  {:>9}  {:>9}  {:>11}  {:>11}  {:>11}  {:>11}  {:>18}",
        "width",
        "main s",
        "elided s",
        "total s",
        "main MiB",
        "elided MiB",
        "heap MiB",
        "RSS d MiB",
        "layer states"
    );
    for w in widths {
        assert!(
            w <= MAX_TABLE_WIDTH,
            "width {w} is past MAX_TABLE_WIDTH = {MAX_TABLE_WIDTH}"
        );
        let rss0 = rss_kib();

        let t0 = Instant::now();
        let main = HalfTables::new(w, 1);
        let t_main = t0.elapsed().as_secs_f64();

        let t1 = Instant::now();
        let elided = HalfTables::new(w - 1, 1);
        let t_elided = t1.elapsed().as_secs_f64();

        let rss1 = rss_kib();
        let (b_main, b_elided) = (main.heap_bytes(), elided.heap_bytes());

        assert_eq!(
            u128::from(main.total()),
            motzkin(w + 1) - motzkin(w),
            "main states at width {w}"
        );
        assert_eq!(
            u128::from(elided.total()),
            motzkin(w) - motzkin(w - 1),
            "blocked states at width {w}"
        );
        let ix = Indexer::new(&main, &elided, Some(w / 2));
        assert_eq!(
            u128::from(ix.size()),
            motzkin(w + 1) - motzkin(w - 1),
            "layer space at width {w}"
        );

        println!(
            "{:>5}  {:>9.2}  {:>9.2}  {:>9.2}  {:>11.1}  {:>11.1}  {:>11.1}  {:>11.1}  {:>18}",
            w,
            t_main,
            t_elided,
            t_main + t_elided,
            mib(b_main as u64),
            mib(b_elided as u64),
            mib((b_main + b_elided) as u64),
            (rss1.saturating_sub(rss0)) as f64 / 1024.0,
            ix.size()
        );
    }
}
