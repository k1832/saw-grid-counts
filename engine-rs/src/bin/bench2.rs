//! M0b benchmark driver (compact encoding + rank-indexed flat array).
//!
//! Usage: `cargo run --release --bin bench2 -- [OPTIONS] [N ...]` (default
//! 14 15 16). Same metrics as `bench`, plus the size of the count array, which
//! is the Motzkin closed form `M_{n+1} - M_{n-1}`.
//!
//! Options:
//!   `--threads T`      rayon workers; `0` (the default) means one per core
//!   `--serial`         the un-partitioned sweep, for the parallel baseline
//!   `--prefix-bits K`  frontier columns indexing the `g`-code partition
//!   `--min-slots S`    layers smaller than this stay serial

use std::time::Instant;

use engine_rs::{Epilogue, Mp61, ParConfig, Sweep2Result, state_space, sweep2, sweep2_par};

/// Peak resident set size in KiB, from `/proc/self/status`.
fn peak_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
}

fn main() {
    let mut cfg = ParConfig::default();
    let mut serial = false;
    let mut targets: Vec<usize> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .unwrap_or_else(|| panic!("{name} needs a value"))
                .parse()
                .unwrap_or_else(|_| panic!("{name} needs an integer"))
        };
        match arg.as_str() {
            "--threads" => cfg.threads = value("--threads"),
            "--prefix-bits" => cfg.prefix_bits = value("--prefix-bits"),
            "--min-slots" => cfg.min_slots = value("--min-slots"),
            "--serial" => serial = true,
            _ => targets.push(arg.parse().expect("N must be an integer")),
        }
    }
    if targets.is_empty() {
        targets = vec![14, 15, 16];
    }

    if serial {
        println!("serial (unpartitioned)");
    } else {
        println!(
            "threads {} (0 = one per core), prefix bits {}, min slots {}",
            cfg.threads, cfg.prefix_bits, cfg.min_slots
        );
    }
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
        let res: Sweep2Result<Mp61> = if serial {
            sweep2(n, Epilogue::Deferred)
        } else {
            sweep2_par(n, Epilogue::Deferred, cfg)
        };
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
