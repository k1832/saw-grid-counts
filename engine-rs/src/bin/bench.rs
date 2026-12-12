//! M0a benchmark driver.
//!
//! Usage: `cargo run --release --bin bench -- [N ...]` (default 14 15 16).
//! Runs the mod-p sweep single-threaded and reports peak live states, total
//! transitions, wall clock and transitions/sec.

use std::time::Instant;

use engine_rs::{Mp61, SweepConfig, sweep};

/// Peak resident set size in KiB, from `/proc/self/status`.
fn peak_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
}

fn main() {
    let args: Vec<usize> = std::env::args()
        .skip(1)
        .map(|a| a.parse().expect("N must be an integer"))
        .collect();
    let targets = if args.is_empty() {
        vec![14, 15, 16]
    } else {
        args
    };

    println!(
        "{:>3}  {:>14}  {:>16}  {:>10}  {:>14}  {:>11}  {:>22}",
        "N", "peak states", "transitions", "secs", "trans/sec", "peak RSS MiB", "a(N) mod 2^61-1"
    );
    for n in targets {
        let cfg = SweepConfig::corner_to_corner(n);
        let t0 = Instant::now();
        let res = sweep::<Mp61>(&cfg);
        let secs = t0.elapsed().as_secs_f64();
        let rss = peak_rss_kib().map_or(0.0, |k| k as f64 / 1024.0);
        println!(
            "{:>3}  {:>14}  {:>16}  {:>10.2}  {:>14.0}  {:>11.0}  {:>22}",
            n,
            res.stats.peak_states,
            res.stats.transitions,
            secs,
            res.stats.transitions as f64 / secs,
            rss,
            res.acc
        );
    }
}
