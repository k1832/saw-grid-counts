//! Milestone M2 driver: the out-of-core sweep, one `a(N)` residue per run.
//!
//! Usage: `cargo run --release --bin m2run -- [OPTIONS] N`
//!
//! Options:
//!   `--dir PATH`       run directory for the two array files, the run log and
//!                      the checkpoint (default `./m2run-N<N>`)
//!   `--split J`        split column; `0` (the default) picks `n / 2`
//!   `--ram-cap SIZE`   bytes the two in-RAM unit buffers may take, with `K`,
//!                      `M` or `G` suffixes (default `24G`)
//!   `--threads T`      rayon workers; `0` means one per core
//!   `--weight MODE`    `mp32` (default, 4 B/slot), `packed2` or `mp61`
//!   `--prime-index I`  `mp32`: entry `I` of `weight::prime_schedule`
//!   `--pass I`         `packed2`: lane primes `2I` and `2I + 1`
//!   `--resume`         continue from the checkpoint in `--dir`
//!   `--stop-after K`   stop cleanly after `K` more phases (crash-safety test)
//!   `--keep`           leave the array files behind
//!
//! Long runs must not be foreground: use
//! `setsid nohup cargo run --release --bin m2run -- ... > log 2>&1 &`.

use engine_rs::{
    DiskWeight, Mp32, Mp61, Packed2, Prime32, PrimePair, RunConfig, RunOutcome, m2disk, state_space,
};

/// Peak resident set size in KiB, from `/proc/self/status`.
fn peak_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
}

fn parse_size(s: &str) -> u64 {
    let (num, mult) = match s.chars().last() {
        Some('K' | 'k') => (&s[..s.len() - 1], 1u64 << 10),
        Some('M' | 'm') => (&s[..s.len() - 1], 1u64 << 20),
        Some('G' | 'g') => (&s[..s.len() - 1], 1u64 << 30),
        _ => (s, 1),
    };
    num.parse::<u64>().expect("--ram-cap needs a size") * mult
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / 1e9
}

fn report<W: DiskWeight>(cfg: &RunConfig, out: &RunOutcome<W>, answer: String, chain: String) {
    let n = cfg.n_cells + 1;
    let slots = state_space(cfg.n_cells);
    // Row-by-row, a phase reads one family and writes the other, so the round
    // trip costs both families twice per row. The brief's estimate counted the
    // main array only; the gap is the blocked block.
    let brief = 2.0 * n as f64 * slots as f64 * W::BYTES as f64;
    println!("N                {}", cfg.n_cells);
    println!("split column     {}", out.split);
    println!(
        "array slots      {slots} ({:.1} GB at {} B)",
        gb(slots as u64 * W::BYTES as u64),
        W::BYTES
    );
    println!(
        "unit shape       {} suffix keys / {} prefix keys, largest {} slots ({:.2} GB)",
        out.suffix_unit_keys,
        out.prefix_unit_keys,
        out.max_unit_slots,
        gb(out.max_unit_slots * W::BYTES as u64)
    );
    println!("phases           {}", out.phases_done);
    println!(
        "wall clock       {:.1} s ({:.2} h)",
        out.secs,
        out.secs / 3600.0
    );
    println!("transitions      {}", out.transitions);
    println!(
        "transitions/sec  {:.3e}",
        out.transitions as f64 / out.secs.max(1e-9)
    );
    println!(
        "bytes read       {} ({:.2} TB)",
        out.bytes_read,
        gb(out.bytes_read) / 1000.0
    );
    println!(
        "bytes written    {} ({:.2} TB)",
        out.bytes_written,
        gb(out.bytes_written) / 1000.0
    );
    if out.unledgered_writes > 0 {
        println!(
            "unledgered        {} ({:.2} TB upper bound, from interrupted phases)",
            out.unledgered_writes,
            gb(out.unledgered_writes) / 1000.0
        );
    }
    println!(
        "written vs brief {:.2}x (brief predicted {:.2} TB from the main array alone)",
        out.bytes_written as f64 / brief,
        brief / 1e12
    );
    println!(
        "peak RSS         {:.0} MiB",
        peak_rss_kib().map_or(0.0, |k| k as f64 / 1024.0)
    );
    println!("run hash         {chain}");
    // OEIS A007764 is indexed by VERTICES per side, the engine by CELLS, so the
    // term this run produces is a(N + 1). Printing the engine's own `N` here
    // would invert the index on the one line a record claim gets quoted from.
    println!(
        "OEIS a({})       {answer}   [N = {} cells, mod the run's prime(s)]",
        cfg.n_cells + 1,
        cfg.n_cells
    );
}

fn main() {
    let mut cfg = RunConfig::new(0, ".");
    cfg.ram_cap = 24 << 30;
    cfg.quiet = false;
    let mut mode = String::from("mp32");
    let mut pass = 0usize;
    let mut dir: Option<String> = None;
    let mut target: Option<usize> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .unwrap_or_else(|| panic!("{name} needs a value"))
        };
        match arg.as_str() {
            "--dir" => dir = Some(value("--dir")),
            "--split" => cfg.split = value("--split").parse().expect("--split"),
            "--ram-cap" => cfg.ram_cap = parse_size(&value("--ram-cap")),
            "--threads" => cfg.threads = value("--threads").parse().expect("--threads"),
            "--weight" => mode = value("--weight"),
            "--pass" | "--prime-index" => pass = value("--pass").parse().expect("--pass"),
            "--stop-after" => {
                cfg.stop_after = Some(value("--stop-after").parse().expect("--stop-after"))
            }
            "--resume" => cfg.resume = true,
            "--keep" => cfg.keep = true,
            other => target = Some(other.parse().expect("N must be an integer")),
        }
    }
    cfg.n_cells = target.expect("give N, the grid side in cells");
    cfg.dir = dir
        .unwrap_or_else(|| format!("m2run-N{}", cfg.n_cells))
        .into();

    match mode.as_str() {
        "mp32" => {
            let ctx = Prime32::from_schedule(pass);
            println!("weight mp32, schedule entry {pass} = {}", ctx.value());
            let out = m2disk::run::<Mp32>(&cfg, ctx);
            let answer = out
                .answer
                .map_or("(stopped early)".into(), |a| a.to_string());
            let chain = out.chain.iter().map(|b| format!("{b:02x}")).collect();
            report(&cfg, &out, answer, chain);
        }
        "packed2" => {
            let ctx = PrimePair::from_schedule(pass);
            println!(
                "weight packed2, pass {pass}: lane 0 = {}, lane 1 = {}",
                ctx.p0.value(),
                ctx.p1.value()
            );
            let out = m2disk::run::<Packed2>(&cfg, ctx);
            let answer = out
                .answer
                .map_or("(stopped early)".into(), |a| a.to_string());
            let chain = out.chain.iter().map(|b| format!("{b:02x}")).collect();
            report(&cfg, &out, answer, chain);
        }
        "mp61" => {
            println!("weight mp61 (2^61-1)");
            let out = m2disk::run::<Mp61>(&cfg, ());
            let answer = out
                .answer
                .map_or("(stopped early)".into(), |a| a.to_string());
            let chain = out.chain.iter().map(|b| format!("{b:02x}")).collect();
            report(&cfg, &out, answer, chain);
        }
        other => panic!("unknown --weight {other}"),
    }
}
