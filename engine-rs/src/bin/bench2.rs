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
//!   `--weight MODE`    `mp61` (default), `packed2` or `mp32`
//!   `--pass I`         `packed2`: schedule pass `I`, i.e. lane primes
//!                      `2I` and `2I+1` of `weight::prime_schedule`
//!   `--prime-index I`  `mp32`: schedule entry `I`

use std::time::Instant;

use engine_rs::{
    Epilogue, Mp32, Mp61, Packed2, ParConfig, Prime32, PrimePair, Sweep2Result, Weight,
    state_space, sweep2_ctx, sweep2_par_ctx,
};

/// Peak resident set size in KiB, from `/proc/self/status`.
fn peak_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
}

fn run<W: Weight + Send + Sync>(
    n: usize,
    serial: bool,
    cfg: ParConfig,
    ctx: W::Ctx,
) -> (Sweep2Result<W>, f64) {
    let t0 = Instant::now();
    let res = if serial {
        sweep2_ctx(n, Epilogue::Deferred, ctx)
    } else {
        sweep2_par_ctx(n, Epilogue::Deferred, cfg, ctx)
    };
    (res, t0.elapsed().as_secs_f64())
}

fn main() {
    let mut cfg = ParConfig::default();
    let mut serial = false;
    let mut mode = String::from("mp61");
    let mut pass = 0usize;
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
            "--pass" | "--prime-index" => pass = value("--pass"),
            "--weight" => mode = args.next().expect("--weight needs a mode"),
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
    let modulus = match mode.as_str() {
        "mp61" => "2^61-1".to_string(),
        "packed2" => {
            let p = PrimePair::from_schedule(pass);
            format!(
                "packed2 pass {pass}: lane 0 = {}, lane 1 = {}",
                p.p0.value(),
                p.p1.value()
            )
        }
        "mp32" => format!(
            "mp32 schedule entry {pass} = {}",
            Prime32::from_schedule(pass).value()
        ),
        other => panic!("unknown --weight {other}"),
    };
    println!("weight {mode} ({modulus})");
    println!(
        "{:>3}  {:>14}  {:>14}  {:>16}  {:>10}  {:>14}  {:>11}  {:>22}",
        "N",
        "peak states",
        "array slots",
        "transitions",
        "secs",
        "trans/sec",
        "peak RSS MiB",
        "a(N) residue"
    );
    for n in targets {
        let (stats, secs, answer) = match mode.as_str() {
            "mp61" => {
                let (r, s) = run::<Mp61>(n, serial, cfg, ());
                (r.stats, s, r.acc.to_string())
            }
            "packed2" => {
                let (r, s) = run::<Packed2>(n, serial, cfg, PrimePair::from_schedule(pass));
                let (lo, hi) = r.acc.lanes();
                (r.stats, s, format!("{lo} {hi}"))
            }
            "mp32" => {
                let (r, s) = run::<Mp32>(n, serial, cfg, Prime32::from_schedule(pass));
                (r.stats, s, r.acc.to_string())
            }
            other => panic!("unknown --weight {other}"),
        };
        let rss = peak_rss_kib().map_or(0.0, |k| k as f64 / 1024.0);
        assert_eq!(
            stats.peak_slots as u128,
            state_space(n),
            "array size must equal the Motzkin closed form"
        );
        // From N = 4 up every slot is reached, so the live count meets the same
        // closed form. Any deviation is an encoding or reachability bug, not a
        // tolerance.
        assert_eq!(
            stats.peak_states as u128,
            state_space(n),
            "peak live states must equal the Motzkin closed form"
        );
        println!(
            "{:>3}  {:>14}  {:>14}  {:>16}  {:>10.2}  {:>14.0}  {:>11.0}  {:>22}",
            n,
            stats.peak_states,
            stats.peak_slots,
            stats.transitions,
            secs,
            stats.transitions as f64 / secs,
            rss,
            answer
        );
    }
}
