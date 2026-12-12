//! Milestone M2 driver: the out-of-core sweep, one `a(N)` residue per run.
//!
//! Usage: `cargo run --release --bin m2run -- [OPTIONS] N`
//!
//! Options:
//!   `--dir PATH`       run directory for the two array files, the run log and
//!                      the checkpoint (default `./m2run-N<N>`)
//!   `--split J`        split column; `0` (the default) picks `n / 2`
//!   `--ram-cap SIZE`   bytes the sweep's own pair of unit buffers may take,
//!                      with `K`, `M` or `G` suffixes (default `24G`). It sizes
//!                      the unit, not the process: the I/O pipeline adds a
//!                      third buffer (`1.5 x`) and `--audit-rate > 0` adds two
//!                      snapshots on top, so budget `2.5 x` this for an
//!                      audited run, `2 x` with `--no-overlap`.
//!   `--threads T`      rayon workers; `0` means one per core
//!   `--io-threads K`   reader threads a unit's prefix-bucket spans are shared
//!                      over (default 16). A unit is one positioned read per
//!                      bucket, and one reader keeps one of them in flight,
//!                      which is latency-bound on a network disk at the `a(27)`
//!                      geometry's ~32 KB spans. `1` is the pre-`--io-threads`
//!                      behaviour. Costs `K x 4 MiB` of staging slabs and is
//!                      invisible to a verifier: the bytes, digests and residue
//!                      do not depend on it
//!   `--problem P`      `saw` (default, OEIS A007764), `hampath`
//!                      (corner-to-corner Hamiltonian paths, OEIS A121788 at
//!                      even `N`) or `hamcycle` (Hamiltonian cycles on the
//!                      `(N+1)x(N+1)` vertex grid, OEIS A003763 at odd `N`)
//!   `--weight MODE`    `mp32` (default, 4 B/slot), `packed2` or `mp61`
//!   `--prime-index I`  `mp32`: entry `I` of `weight::prime_schedule`
//!   `--pass I`         `packed2`: lane primes `2I` and `2I + 1`
//!   `--resume`         continue from the checkpoint in `--dir`
//!   `--stop-after K`   stop cleanly after `K` more phases (crash-safety test)
//!   `--keep`           leave the array files behind
//!   `--no-overlap`     read, compute and write one unit at a time instead of
//!                      pipelining them. Costs one unit buffer less and hides
//!                      no I/O; for A/B measurement, not for production
//!   `--plan`           print what the run would cost — array and file bytes,
//!                      unit shape, resident RAM, bytes written a pass — and
//!                      exit. Creates no run directory and no array file, and
//!                      touches no manifest, checkpoint or `run.log`. The
//!                      sizing comes from [`engine_rs::m2disk::plan`], which is
//!                      the code the real sweep sizes itself with
//!
//! Milestone M3 (the integrity layer of the paper's Section 5 — random
//! hardware faults, not an adversary):
//!
//!   `--audit-rate P`   probability that a unit is recomputed from its input
//!                      snapshot and compared bit for bit (default `1/64`;
//!                      `0` disables)
//!   `--audit-seed S`   seed of the audit sampler, recorded in the manifest
//!   `--no-readback`    skip re-deriving each phase's input digest (for
//!                      measuring what that check costs; not for real runs)
//!   `--inject FAULT`   deliberately corrupt the run so a check can be seen to
//!                      fire: `audit-replay` or `written-bit:<phase>`. Prints a
//!                      banner; never use on a run whose residue you intend to
//!                      keep.
//!
//! Every run writes `manifest.txt` beside `run.log`; `m3verify --dir <dir>`
//! checks it.
//!
//! Long runs must not be foreground: use
//! `setsid nohup cargo run --release --bin m2run -- ... > log 2>&1 &`.

use engine_rs::{
    DiskWeight, Fault, Mp32, Mp61, Packed2, Prime32, PrimePair, Problem, RunConfig, RunOutcome,
    m2disk, state_space,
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

/// Seconds as `1234.5 s` or `1234.5 s (0.34 h)` once an hour is in play.
fn hms(secs: f64) -> String {
    if secs >= 3600.0 {
        format!("{secs:.1} s ({:.2} h)", secs / 3600.0)
    } else {
        format!("{secs:.1} s")
    }
}

fn report<W: DiskWeight>(cfg: &RunConfig, out: &RunOutcome<W>, answer: String, chain: String) {
    let n = cfg.n_cells + 1;
    let slots = state_space(cfg.problem, cfg.n_cells);
    // Row-by-row, a phase reads one family and writes the other, so the round
    // trip costs both families twice per row. The brief's estimate counted the
    // main array only; the gap is the blocked block.
    let brief = 2.0 * n as f64 * slots as f64 * W::BYTES as f64;
    println!("problem          {}", cfg.problem.tag());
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
    // Read, compute and write run concurrently when the pipeline is on, so
    // these are busy times per stage, not a partition of the wall clock. The
    // line that matters is the stall: what is left of the reads once the
    // compute has hidden what it can.
    println!(
        "io               {}, {} reader threads ({} read / {} compute / {} write, stalled {})",
        if out.overlap {
            "overlapped"
        } else {
            "serial (--no-overlap)"
        },
        cfg.io_threads,
        hms(out.read_secs),
        hms(out.compute_secs),
        hms(out.write_secs),
        hms(out.stall_secs)
    );
    if out.overlap {
        println!(
            "io hidden        {:.1}% of the read+write time is off the critical path",
            100.0 * (1.0 - out.stall_secs / (out.read_secs + out.write_secs).max(1e-9))
        );
    } else {
        // Nothing is hidden without the pipeline, and the run measures no stall
        // because there is nowhere for one to appear: the whole read+write time
        // *is* the critical path.
        println!(
            "io hidden        0% (serial): all {} of read+write is on the critical path",
            hms(out.read_secs + out.write_secs)
        );
    }
    println!(
        "audits           {} of {} units recomputed and compared ({:.1} s, {:.1}% of wall)",
        out.audited_units,
        out.units,
        out.audit_secs,
        100.0 * out.audit_secs / out.secs.max(1e-9)
    );
    println!("run hash         {chain}");
    println!("manifest         {}", out.manifest.display());
    println!(
        "manifest mac     {}",
        out.manifest_mac
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    // Each sequence carries its own indexing trap, and this is the one line a
    // record claim gets quoted from, so each gets its own statement rather than
    // one shared format string.
    match cfg.problem {
        // A007764 is indexed by VERTICES per side, the engine by CELLS, so the
        // term this run produces is a(N + 1).
        Problem::Saw => println!(
            "OEIS a({})       {answer}   [N = {} cells, mod the run's prime(s)]",
            cfg.n_cells + 1,
            cfg.n_cells
        ),
        // A121788 is indexed by cells, and counts *longest* corner-to-corner
        // paths: those are Hamiltonian only when the vertex count per side is
        // odd, so this run reproduces it at even N and is 0 at odd N.
        Problem::HamPath => println!(
            "A121788({})      {answer}   [N = {} cells, corner-to-corner Hamiltonian \
             paths on {n}x{n} vertices{}, mod the run's prime(s)]",
            cfg.n_cells,
            cfg.n_cells,
            if cfg.n_cells.is_multiple_of(2) {
                ""
            } else {
                "; 0 by parity, and A121788 lists a longer non-Hamiltonian path count here"
            }
        ),
        // A003763 is indexed by half the vertices per side, so it has a term
        // only at odd N; at even N the grid has an odd side and the count is 0.
        Problem::HamCycle => println!(
            "A003763({})      {answer}   [N = {} cells, Hamiltonian cycles on \
             {n}x{n} vertices{}, mod the run's prime(s)]",
            if cfg.n_cells.is_multiple_of(2) {
                "-".to_string()
            } else {
                cfg.n_cells.div_ceil(2).to_string()
            },
            cfg.n_cells,
            if cfg.n_cells.is_multiple_of(2) {
                "; 0 by parity"
            } else {
                ""
            }
        ),
    }
}

/// Writes the pass's residues where `rnscheck` and `m3verify` can find them.
///
/// One line per prime, so concatenating the `residues.txt` of every pass of one
/// `N` gives exactly the redundant set the provisioning rule asks for. `mp61`
/// is left out on purpose: its modulus is wider than the 32 bits the RNS tool's
/// Garner step keeps in a `u64`, and it is a development mode, not a production
/// lane.
fn write_residues(cfg: &RunConfig, lines: &[(u32, String)]) {
    let path = cfg.dir.join("residues.txt");
    let (header, label) = match cfg.problem {
        Problem::Saw => (
            format!("# OEIS a({}) = N {} cells", cfg.n_cells + 1, cfg.n_cells),
            format!("a{}", cfg.n_cells + 1),
        ),
        Problem::HamPath => (
            format!("# A121788({}) = N {0} cells", cfg.n_cells),
            format!("hampath{}", cfg.n_cells),
        ),
        Problem::HamCycle => (
            format!(
                "# Hamiltonian cycles on {0}x{0} vertices = N {1} cells",
                cfg.n_cells + 1,
                cfg.n_cells
            ),
            format!("hamcycle{}", cfg.n_cells),
        ),
    };
    let mut body = format!("{header}, engine-rs m2run\n");
    for (p, v) in lines {
        body.push_str(&format!(
            "{p} {v} {label}-{}\n",
            cfg.dir
                .file_name()
                .map_or("run", |s| s.to_str().unwrap_or("run"))
        ));
    }
    std::fs::write(&path, body).expect("residue file");
    println!("residues         {}", path.display());
}

fn main() {
    let mut cfg = RunConfig::new(0, ".");
    cfg.ram_cap = 24 << 30;
    cfg.quiet = false;
    cfg.audit_rate = engine_rs::DEFAULT_AUDIT_RATE;
    let mut mode = String::from("mp32");
    let mut pass = 0usize;
    let mut dir: Option<String> = None;
    let mut target: Option<usize> = None;
    let mut plan_only = false;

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
            "--io-threads" => {
                cfg.io_threads = value("--io-threads").parse().expect("--io-threads");
                assert!(cfg.io_threads >= 1, "--io-threads must be at least 1");
            }
            "--weight" => mode = value("--weight"),
            "--problem" => {
                let tag = value("--problem");
                cfg.problem = Problem::parse(&tag)
                    .unwrap_or_else(|| panic!("--problem takes saw, hampath or hamcycle"));
            }
            "--pass" | "--prime-index" => pass = value("--pass").parse().expect("--pass"),
            "--stop-after" => {
                cfg.stop_after = Some(value("--stop-after").parse().expect("--stop-after"))
            }
            "--resume" => cfg.resume = true,
            "--no-overlap" => cfg.overlap = false,
            "--plan" => plan_only = true,
            "--keep" => cfg.keep = true,
            "--audit-rate" => {
                cfg.audit_rate = value("--audit-rate").parse().expect("--audit-rate");
                assert!(
                    (0.0..=1.0).contains(&cfg.audit_rate),
                    "--audit-rate is a probability"
                );
            }
            "--audit-seed" => cfg.audit_seed = value("--audit-seed").parse().expect("--audit-seed"),
            "--no-readback" => cfg.verify_reads = false,
            "--inject" => {
                let spec = value("--inject");
                cfg.fault = Some(
                    Fault::parse(&spec)
                        .unwrap_or_else(|| panic!("--inject takes audit-replay or written-bit:N")),
                );
            }
            other => target = Some(other.parse().expect("N must be an integer")),
        }
    }
    cfg.n_cells = target.expect("give N, the grid side in cells");
    cfg.dir = dir
        .unwrap_or_else(|| format!("m2run-N{}", cfg.n_cells))
        .into();

    if plan_only {
        // The sizing alone: no directory, no files, no pool, no manifest. Only
        // the weight's slot width is needed, and `tag_bytes` reads it off the
        // mode string the same way a verifier reads it off a manifest.
        let slot_bytes =
            Mp32::tag_bytes(&mode).unwrap_or_else(|| panic!("unknown --weight {mode}"));
        m2disk::plan(&cfg, slot_bytes).print();
        return;
    }

    if let Some(f) = cfg.fault {
        println!("################################################################");
        println!("## FAULT INJECTION ARMED: {f:?}");
        println!("## This run is deliberately corrupted. Its residue is garbage.");
        println!("################################################################");
    }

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
            if let Some(a) = out.answer {
                write_residues(&cfg, &[(ctx.value(), a.value().to_string())]);
            }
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
            if let Some(a) = out.answer {
                let (lo, hi) = a.lanes();
                write_residues(
                    &cfg,
                    &[
                        (ctx.p0.value(), lo.to_string()),
                        (ctx.p1.value(), hi.to_string()),
                    ],
                );
            }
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
