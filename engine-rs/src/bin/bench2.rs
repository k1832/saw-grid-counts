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
//!   `--inplace`        one array instead of two, at the cost of per-thread
//!                      scratch; see `--group-stats` for what that costs
//!   `--problem P`      `saw` (default, OEIS A007764), `hampath`
//!                      (corner-to-corner Hamiltonian paths) or `hamcycle`
//!                      (Hamiltonian cycles on the `(N+1)x(N+1)` vertex grid)
//!   `--weight MODE`    `mp61` (default), `packed2` or `mp32`
//!   `--pass I`         `packed2`: schedule pass `I`, i.e. lane primes
//!                      `2I` and `2I+1` of `weight::prime_schedule`
//!   `--prime-index I`  `mp32`: schedule entry `I`
//!   `--group-stats`    print the `g`-code group size distribution and the
//!                      in-place scratch bound it implies, and run nothing

use std::time::Instant;

use engine_rs::{
    Epilogue, Mp32, Mp61, Packed2, ParConfig, Prime32, PrimePair, Problem, Sweep2Result, Weight,
    group_input_sizes, state_space, sweep2_ctx, sweep2_par_ctx,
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
    problem: Problem,
    serial: bool,
    cfg: ParConfig,
    ctx: W::Ctx,
) -> (Sweep2Result<W>, f64) {
    let t0 = Instant::now();
    let res = if serial {
        sweep2_ctx(n, problem, Epilogue::Deferred, ctx)
    } else {
        sweep2_par_ctx(n, problem, Epilogue::Deferred, cfg, ctx)
    };
    (res, t0.elapsed().as_secs_f64())
}

/// The `g`-code group sizes, and the scratch the in-place sweep needs.
///
/// The bound that matters in practice is `threads x the LARGEST group in the
/// whole plan`: per-thread scratch buffers are reused across ~1100 layers and
/// never shrink, so every worker eventually holds one sized by the biggest
/// group it ever drew. The "top T/tot" column below (the `threads` largest
/// groups of one layer together) is the counterfactual for per-layer freeing,
/// NOT the real bound — the measured N=23 run held 40.7% of the array in
/// scratch, matching threads x max-group, against this tool's 17.8% headline.
fn group_stats(n: usize, problem: Problem, cfg: ParConfig, bytes_per_slot: usize) {
    let threads = if cfg.threads == 0 {
        std::thread::available_parallelism().map_or(1, |t| t.get())
    } else {
        cfg.threads
    };
    let total = state_space(problem, n);
    println!(
        "N = {n}, {total} array slots, prefix bits {} (capped at {}), {threads} threads",
        cfg.prefix_bits,
        n / 2,
    );
    println!(
        "{:>6}  {:>7}  {:>14}  {:>9}  {:>9}  {:>13}",
        "layer", "groups", "max group", "max/total", "top T/tot", "top T MiB"
    );
    let mut worst = 0f64;
    let mut worst_bytes = 0f64;
    let mut max_group = 0u64;
    for (layer, mut sizes) in group_input_sizes(n, problem, Epilogue::Deferred, cfg) {
        let groups = sizes.len();
        sizes.sort_unstable_by(|a, b| b.cmp(a));
        max_group = max_group.max(sizes[0]);
        let top: u64 = sizes.iter().take(threads).sum();
        // Against the whole array, not the layer's own family: the scratch has
        // to be paid on top of the one array that sits there all sweep.
        let frac = top as f64 / total as f64;
        let mib = top as f64 * bytes_per_slot as f64 / (1024.0 * 1024.0);
        worst = worst.max(frac);
        worst_bytes = worst_bytes.max(mib);
        println!(
            "{:>6}  {:>7}  {:>14}  {:>8.3}%  {:>8.3}%  {:>13.1}",
            layer,
            groups,
            sizes[0],
            100.0 * sizes[0] as f64 / total as f64,
            100.0 * frac,
            mib
        );
    }
    println!(
        "worst single-layer shape (per-layer-freeing counterfactual): {:.3}% \
         of the array, {:.1} MiB at {} B/slot",
        100.0 * worst,
        worst_bytes,
        bytes_per_slot
    );
    println!(
        "steady-state bound (buffers reused, never shrink): threads x max \
         group = {:.3}% of the array, {:.1} MiB",
        100.0 * threads as f64 * max_group as f64 / total as f64,
        threads as f64 * max_group as f64 * bytes_per_slot as f64 / (1024.0 * 1024.0),
    );
}

fn main() {
    let mut cfg = ParConfig::default();
    let mut serial = false;
    let mut stats_only = false;
    let mut mode = String::from("mp61");
    let mut problem = Problem::Saw;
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
            "--problem" => {
                let tag = args.next().expect("--problem needs a name");
                problem = Problem::parse(&tag)
                    .unwrap_or_else(|| panic!("--problem takes saw, hampath or hamcycle"));
            }
            "--serial" => serial = true,
            "--inplace" => cfg.in_place = true,
            "--group-stats" => stats_only = true,
            _ => targets.push(arg.parse().expect("N must be an integer")),
        }
    }
    if targets.is_empty() {
        targets = vec![14, 15, 16];
    }

    if stats_only {
        let bytes = match mode.as_str() {
            "mp61" | "packed2" => 8,
            "mp32" => 4,
            other => panic!("unknown --weight {other}"),
        };
        for n in targets {
            group_stats(n, problem, cfg, bytes);
        }
        return;
    }

    if serial {
        println!("serial (unpartitioned)");
    } else {
        println!(
            "threads {} (0 = one per core), prefix bits {}, min slots {}, {}",
            cfg.threads,
            cfg.prefix_bits,
            cfg.min_slots,
            if cfg.in_place {
                "in place (one array)"
            } else {
                "double buffered"
            }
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
    println!("problem {}", problem.tag());
    println!("weight {mode} ({modulus})");
    println!(
        "{:>3}  {:>14}  {:>14}  {:>16}  {:>10}  {:>14}  {:>11}  {:>11}  {:>22}",
        "N",
        "peak states",
        "array slots",
        "transitions",
        "secs",
        "trans/sec",
        "peak RSS MiB",
        "scratch MiB",
        "a(N) residue"
    );
    for n in targets {
        let (stats, secs, answer, slot_bytes) = match mode.as_str() {
            "mp61" => {
                let (r, s) = run::<Mp61>(n, problem, serial, cfg, ());
                (r.stats, s, r.acc.to_string(), size_of::<Mp61>())
            }
            "packed2" => {
                let (r, s) =
                    run::<Packed2>(n, problem, serial, cfg, PrimePair::from_schedule(pass));
                let (lo, hi) = r.acc.lanes();
                (r.stats, s, format!("{lo} {hi}"), size_of::<Packed2>())
            }
            "mp32" => {
                let (r, s) = run::<Mp32>(n, problem, serial, cfg, Prime32::from_schedule(pass));
                (r.stats, s, r.acc.to_string(), size_of::<Mp32>())
            }
            other => panic!("unknown --weight {other}"),
        };
        let rss = peak_rss_kib().map_or(0.0, |k| k as f64 / 1024.0);
        // Printed before the invariants are checked: a record-scale row is
        // hours of work, and a tripped assertion should not also destroy the
        // residue it was checking alongside.
        println!(
            "{:>3}  {:>14}  {:>14}  {:>16}  {:>10.2}  {:>14.0}  {:>11.0}  {:>11.1}  {:>22}",
            n,
            stats.peak_states,
            stats.peak_slots,
            stats.transitions,
            secs,
            stats.transitions as f64 / secs,
            rss,
            (stats.peak_scratch_slots * slot_bytes) as f64 / (1024.0 * 1024.0),
            answer
        );
        assert_eq!(
            stats.peak_slots as u128,
            state_space(problem, n),
            "array size must equal the Motzkin closed form"
        );
        // For `saw` from N = 4 up every slot is reachable, so the live count
        // normally meets the same closed form — but "live" skips residues that
        // are 0 mod the run's prime, so at record scale a true count divisible
        // by a 31-bit prime would legitimately fall one short. Warn, don't
        // assert: peak_slots above is the prime-independent invariant.
        //
        // The Hamiltonian problems reach only a fraction of their array (3-40%,
        // `notes/hamiltonian-side-quests.md` §2), so a gap there is the norm and
        // saying so every row would be noise.
        if problem == Problem::Saw && stats.peak_states as u128 != state_space(problem, n) {
            eprintln!(
                "note: peak live states {} != closed form {} — expected only \
                 when some true count is divisible by the modulus",
                stats.peak_states,
                state_space(problem, n)
            );
        }
    }
}
