//! M0b benchmark driver (compact encoding + rank-indexed flat array).
//!
//! Usage: `cargo run --release --bin bench2 -- [N ...]` (default 14 15 16).
//! Same metrics as `bench`, plus the size of the count array, which is the
//! Motzkin closed form `M_{n+1} - M_{n-1}`.

use std::time::Instant;

use engine_rs::{Epilogue, Mp61, state_space, sweep2};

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
        "{:>3}  {:>14}  {:>14}  {:>16}  {:>10}  {:>14}  {:>11}  {:>22}",
        "N",
        "peak states",
        "array slots",
        "transitions",
        "secs",
        "trans/sec",
        "peak RSS MiB",
        "a(N) mod 2^61-1"
    );
    for n in targets {
        let t0 = Instant::now();
        let res = sweep2::<Mp61>(n, Epilogue::Deferred);
        let secs = t0.elapsed().as_secs_f64();
        let rss = peak_rss_kib().map_or(0.0, |k| k as f64 / 1024.0);
        assert_eq!(
            res.stats.peak_slots as u128,
            state_space(n),
            "array size must equal the Motzkin closed form"
        );
        println!(
            "{:>3}  {:>14}  {:>14}  {:>16}  {:>10.2}  {:>14.0}  {:>11.0}  {:>22}",
            n,
            res.stats.peak_states,
            res.stats.peak_slots,
            res.stats.transitions,
            secs,
            res.stats.transitions as f64 / secs,
            rss,
            res.acc
        );
    }
}
