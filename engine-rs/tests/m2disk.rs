//! Gates for the out-of-core M2 engine (`src/m2disk.rs`).
//!
//! The claim under test is that moving the count array to a file changes
//! nothing: the same layer plan, the same transitions, the same arithmetic, so
//! the same array and the same `a(N)`. Everything here is therefore a
//! comparison against [`engine_rs::sweep2`], not against a stored expectation.

use std::collections::BTreeMap;
use std::path::PathBuf;

use engine_rs::{
    Compact, Epilogue, Indexer, Mp32, Mp61, Packed2, Prime32, PrimePair, Problem, RunConfig,
    Weight, m2disk, sweep2_ctx,
};

/// A run directory that removes itself, so a failing test leaves no gigabytes
/// behind and a passing one leaves no state for the next.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("m2disk-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The in-RAM sweep's answer and final population, as the disk engine must
/// reproduce them.
fn reference<W: Weight + Send + Sync>(n_cells: usize, ctx: W::Ctx) -> (W, BTreeMap<Compact, W>) {
    let mut population = BTreeMap::new();
    let plan_len = 2 * (n_cells + 1) * n_cells;
    let res = engine_rs::sweep2_with_hook_ctx::<W>(
        n_cells,
        Problem::Saw,
        Epilogue::Deferred,
        ctx,
        |k, ix: &Indexer, w: &[W], _| {
            if k == plan_len {
                population = dense_population(ix, w);
            }
        },
    );
    (res.acc, population)
}

fn dense_population<W: Weight>(ix: &Indexer, w: &[W]) -> BTreeMap<Compact, W> {
    let zero = W::default();
    let mut out = BTreeMap::new();
    ix.for_each(|rank, st| {
        let v = &w[rank as usize];
        if *v != zero {
            out.insert(st, v.clone());
        }
    });
    out
}

fn config(dir: &Scratch, n_cells: usize, split: usize, ram_cap: u64) -> RunConfig {
    let mut cfg = RunConfig::new(n_cells, dir.0.clone());
    cfg.split = split;
    cfg.ram_cap = ram_cap;
    cfg.keep = true;
    cfg
}

/// GATE 1a: the disk engine's `a(N)` and its whole final array agree with the
/// in-RAM sweep, at every legal split column.
#[test]
fn matches_the_in_ram_sweep_at_every_split() {
    for n_cells in 1..=9usize {
        let n = n_cells + 1;
        let (want, want_pop) = reference::<Mp61>(n_cells, ());
        for split in 1..=n - 2 {
            let dir = Scratch::new(&format!("split-{n_cells}-{split}"));
            // A small cap forces the smallest legal unit, i.e. as many units as the
            // schedule allows.
            let cfg = config(&dir, n_cells, split, 1 << 16);
            let out = m2disk::run::<Mp61>(&cfg, ());
            assert_eq!(
                out.answer.expect("finished run"),
                want,
                "a({n_cells}) at split {split}"
            );
            assert_eq!(
                m2disk::final_population::<Mp61>(&cfg, ()),
                want_pop,
                "final array at N = {n_cells}, split {split}"
            );
            assert_eq!(out.phases_done, 2 * n);
        }
    }
}

/// GATE 1b: the same, at `N = 10 .. 13`, where the array is big enough that the
/// units really are partial and both weight widths get exercised.
#[test]
fn matches_the_in_ram_sweep_at_n10_to_n13() {
    for n_cells in 10..=13usize {
        let ctx = Prime32::from_schedule(0);
        let (want, want_pop) = reference::<Mp32>(n_cells, ctx);
        // Two splits per size: one near the middle, one hard against the low
        // end, where phase A is two layers and phase B is nearly the whole row.
        for split in [n_cells.div_ceil(2), 2] {
            let dir = Scratch::new(&format!("mid-{n_cells}-{split}"));
            let cfg = config(&dir, n_cells, split, 1 << 20);
            let out = m2disk::run::<Mp32>(&cfg, ctx);
            assert_eq!(
                out.answer.expect("finished run"),
                want,
                "a({n_cells}) at split {split}"
            );
            assert_eq!(
                m2disk::final_population::<Mp32>(&cfg, ctx),
                want_pop,
                "final array at N = {n_cells}, split {split}"
            );
        }
    }
}

/// Every weight width lands on disk and comes back unchanged.
#[test]
fn every_weight_width_round_trips() {
    let n_cells = 7;
    let split = 3;
    for pass in 0..2usize {
        let primes = PrimePair::from_schedule(pass);
        let dir = Scratch::new(&format!("packed-{pass}"));
        let cfg = config(&dir, n_cells, split, 1 << 16);
        let got = m2disk::run::<Packed2>(&cfg, primes)
            .answer
            .expect("finished run");
        let want = sweep2_ctx::<Packed2>(n_cells, Problem::Saw, Epilogue::Deferred, primes);
        assert_eq!(got, want.acc, "packed2 pass {pass}");
    }
    let ctx = Prime32::from_schedule(3);
    let dir = Scratch::new("mp32-single");
    let cfg = config(&dir, n_cells, split, 1 << 16);
    let got = m2disk::run::<Mp32>(&cfg, ctx).answer.expect("finished run");
    let want = engine_rs::count_paths2_ctx::<Mp32>(n_cells, ctx);
    assert_eq!(got, want);
}

/// The run hash commits to the array, not to how the run was chopped up: two
/// `--ram-cap` settings, and hence two unit granularities, must chain to the
/// same digest.
#[test]
fn the_chain_hash_is_independent_of_the_ram_cap() {
    let n_cells = 11;
    let split = 6;
    let mut hashes = Vec::new();
    for cap in [1u64 << 16, 1 << 18, 1 << 24] {
        let dir = Scratch::new(&format!("cap-{cap}"));
        let cfg = config(&dir, n_cells, split, cap);
        let out = m2disk::run::<Mp61>(&cfg, ());
        hashes.push((out.chain, out.suffix_unit_keys, out.prefix_unit_keys));
    }
    assert_ne!(
        (hashes[0].1, hashes[0].2),
        (hashes[2].1, hashes[2].2),
        "the caps must actually pick different unit shapes"
    );
    assert_eq!(hashes[0].0, hashes[1].0);
    assert_eq!(hashes[0].0, hashes[2].0);
}

/// GATE 4: a run stopped part way and resumed produces the same residue and the
/// same chain hash as one that ran straight through.
#[test]
fn resuming_reproduces_the_uninterrupted_run() {
    let n_cells = 9;
    let split = 4;
    let ctx = Prime32::from_schedule(1);

    let whole_dir = Scratch::new("resume-whole");
    let whole = m2disk::run::<Mp32>(&config(&whole_dir, n_cells, split, 1 << 16), ctx);

    let part_dir = Scratch::new("resume-part");
    let mut cfg = config(&part_dir, n_cells, split, 1 << 16);
    cfg.stop_after = Some(7);
    let stopped = m2disk::run::<Mp32>(&cfg, ctx);
    assert_eq!(stopped.phases_done, 7);
    assert!(stopped.answer.is_none(), "a stopped run has no answer");

    cfg.stop_after = None;
    cfg.resume = true;
    let resumed = m2disk::run::<Mp32>(&cfg, ctx);
    assert_eq!(resumed.answer, whole.answer, "residue after resume");
    assert_eq!(resumed.chain, whole.chain, "chain hash after resume");
    assert_eq!(resumed.phases_done, whole.phases_done);
    assert_eq!(
        resumed.bytes_written, whole.bytes_written,
        "a resumed run rewrites exactly the phases it repeats"
    );
}

/// The same, stopping on an *even* phase count.
///
/// Parity decides which file the checkpoint names and which family it is read
/// back in, so the two cases exercise different halves of the resume check —
/// and only a resume that succeeds proves the array digest was recomputed the
/// same way it was written.
#[test]
fn resuming_on_the_other_file_parity_also_reproduces_the_run() {
    let n_cells = 8;
    let split = 4;
    let ctx = Prime32::from_schedule(2);

    let whole_dir = Scratch::new("resume-even-whole");
    let whole = m2disk::run::<Mp32>(&config(&whole_dir, n_cells, split, 1 << 16), ctx);

    let part_dir = Scratch::new("resume-even-part");
    let mut cfg = config(&part_dir, n_cells, split, 1 << 16);
    cfg.stop_after = Some(8);
    assert_eq!(m2disk::run::<Mp32>(&cfg, ctx).phases_done, 8);

    cfg.stop_after = None;
    cfg.resume = true;
    let resumed = m2disk::run::<Mp32>(&cfg, ctx);
    assert_eq!(resumed.answer, whole.answer);
    assert_eq!(resumed.chain, whole.chain);
}

/// A resume onto a corrupted array must refuse.
///
/// The checkpoint carries the hash of the file it names — the last completed
/// phase's own digest — and `--resume` re-derives it before continuing. Without
/// that check a single flipped byte would ride the rest of the run and come out
/// as a residue nobody could distinguish from a real one.
#[test]
fn resuming_onto_a_corrupted_array_is_refused() {
    let dir = Scratch::new("resume-corrupt");
    let mut cfg = config(&dir, 7, 3, 1 << 16);
    cfg.stop_after = Some(4);
    let stopped = m2disk::run::<Mp32>(&cfg, Prime32::from_schedule(0));
    assert_eq!(stopped.phases_done, 4, "an even phase count names arr0");

    // Flip the low bit of one slot well inside the array, in the file the
    // checkpoint names.
    let path = dir.0.join("arr0.bin");
    let mut bytes = std::fs::read(&path).expect("read array");
    let at = bytes.len() / 2;
    bytes[at] ^= 1;
    std::fs::write(&path, &bytes).expect("write array");

    cfg.stop_after = None;
    cfg.resume = true;
    let refused = std::panic::catch_unwind(move || {
        m2disk::run::<Mp32>(&cfg, Prime32::from_schedule(0));
    });
    // The message matters as much as the panic: a resume can also die on a
    // wrong prime, a wrong split or a missing file, and this test would pass
    // for any of those if it only checked that something went wrong.
    let why = refused
        .expect_err("resume accepted a corrupted array")
        .downcast::<String>()
        .expect("panic payload");
    assert!(
        why.contains("does not match its recorded hash"),
        "resume died of something other than the corruption: {why}"
    );
}

/// A resume that names different arithmetic, a different `N` or a different
/// split must refuse rather than continue into a mixed array.
#[test]
fn resuming_with_different_parameters_is_refused() {
    let dir = Scratch::new("resume-guard");
    let mut cfg = config(&dir, 6, 3, 1 << 16);
    cfg.stop_after = Some(3);
    m2disk::run::<Mp32>(&cfg, Prime32::from_schedule(0));

    cfg.stop_after = None;
    cfg.resume = true;
    let wrong_prime = std::panic::catch_unwind(|| {
        m2disk::run::<Mp32>(&cfg, Prime32::from_schedule(1));
    });
    assert!(wrong_prime.is_err(), "resume ignored a changed prime");

    let mut other = cfg.clone();
    other.split = 2;
    let wrong_split = std::panic::catch_unwind(move || {
        m2disk::run::<Mp32>(&other, Prime32::from_schedule(0));
    });
    assert!(wrong_split.is_err(), "resume ignored a changed split");
}

/// GATE 2, small end: `a(14) .. a(17)` out of core against the in-RAM engine,
/// with a cap small enough to force many units. Heavier sizes are driven from
/// the command line by `src/bin/m2run.rs`.
#[test]
#[ignore = "minutes: a(14)..a(17) twice each"]
fn reproduces_a14_through_a17() {
    for n_cells in 14..=17usize {
        let ctx = Prime32::from_schedule(0);
        let want = engine_rs::count_paths2_ctx::<Mp32>(n_cells, ctx);
        let dir = Scratch::new(&format!("mid2-{n_cells}"));
        let mut cfg = config(&dir, n_cells, 0, 64 << 20);
        cfg.keep = false;
        let got = m2disk::run::<Mp32>(&cfg, ctx).answer.expect("finished");
        assert_eq!(got, want, "a({n_cells})");
    }
}

/// The pipeline changes nothing a verifier can see.
///
/// `--no-overlap` runs the unit stages strictly one after another, the default
/// runs them as a three-stage pipeline on three threads of control. The reads,
/// the audit draws and the per-bucket hashing all have to land in the same
/// order for that to be safe, so this compares the two runs on everything the
/// run publishes: the manifest text (which carries no timing field — see
/// `manifest.rs` — so the timing filter below is a guard, not a fix), the run
/// hash, the residue, both byte ledgers, the unit and audit counts, and the
/// whole final array.
#[test]
fn overlapping_the_io_changes_nothing_a_verifier_can_see() {
    let n_cells = 11;
    let split = 6;
    let ctx = Prime32::from_schedule(1);

    // A cap small enough for many units per phase — the pipeline is a no-op at
    // one unit — and an audit rate high enough that the sampler is exercised.
    let mut runs = Vec::new();
    for overlap in [true, false] {
        let dir = Scratch::new(&format!("overlap-{overlap}"));
        let mut cfg = config(&dir, n_cells, split, 1 << 18);
        cfg.overlap = overlap;
        cfg.audit_rate = 0.25;
        let out = m2disk::run::<Mp32>(&cfg, ctx);
        assert!(
            out.units >= 40,
            "{} units is too few to pipeline",
            out.units
        );
        assert!(out.audited_units > 0, "the audit never fired");
        let manifest = std::fs::read_to_string(&out.manifest).expect("manifest");
        let population = m2disk::final_population::<Mp32>(&cfg, ctx);
        runs.push((out, manifest, population, dir));
    }

    let (a, b) = (&runs[0], &runs[1]);
    assert_eq!(
        without_timings(&a.1),
        without_timings(&b.1),
        "the manifests of an overlapped and a serial run differ"
    );
    assert_eq!(a.0.chain, b.0.chain, "run hash");
    assert_eq!(a.0.answer, b.0.answer, "residue");
    assert_eq!(a.0.manifest_mac, b.0.manifest_mac, "manifest mac");
    assert_eq!(a.0.bytes_read, b.0.bytes_read, "bytes read");
    assert_eq!(a.0.bytes_written, b.0.bytes_written, "bytes written");
    assert_eq!(a.0.transitions, b.0.transitions, "transitions");
    assert_eq!(a.0.units, b.0.units, "units");
    assert_eq!(a.0.audited_units, b.0.audited_units, "audited units");
    assert_eq!(a.0.max_unit_slots, b.0.max_unit_slots, "largest unit");
    assert_eq!(a.2, b.2, "final array");

    assert!(a.0.overlap && !b.0.overlap, "the two modes must differ");
    // The instrument itself: a pipelined run measures a compute stage and an
    // I/O stage that really did run at the same time.
    assert!(a.0.read_secs > 0.0 && a.0.write_secs > 0.0 && a.0.compute_secs > 0.0);
}

/// Manifest lines with any timing field dropped.
///
/// The manifest deliberately carries none (`src/manifest.rs`: timings are
/// nondeterministic and are not chained), so this is a guard against a future
/// field quietly breaking the comparison above rather than something the
/// current format needs.
fn without_timings(manifest: &str) -> Vec<String> {
    manifest
        .lines()
        .map(|line| {
            line.split_whitespace()
                .filter(|f| {
                    let key = f.split('=').next().unwrap_or(f);
                    !matches!(key, "secs" | "seconds" | "wall" | "elapsed")
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

/// A resume across the two modes still lands on one run.
///
/// The pipeline holds a phase's output in RAM until the writer has drained it,
/// so the question a kill asks is whether anything was committed early. It
/// cannot have been: the checkpoint is written after the phase's file is
/// fsynced, whichever thread wrote the bytes. Stopping an overlapped run and
/// resuming it without the overlap (a mid-campaign binary swap, in effect) must
/// therefore reproduce the uninterrupted run exactly.
#[test]
fn a_run_stopped_in_one_mode_resumes_in_the_other() {
    let n_cells = 9;
    let split = 4;
    let ctx = Prime32::from_schedule(1);

    let whole_dir = Scratch::new("overlap-resume-whole");
    let whole = m2disk::run::<Mp32>(&config(&whole_dir, n_cells, split, 1 << 16), ctx);

    let part_dir = Scratch::new("overlap-resume-part");
    let mut cfg = config(&part_dir, n_cells, split, 1 << 16);
    cfg.stop_after = Some(7);
    assert_eq!(m2disk::run::<Mp32>(&cfg, ctx).phases_done, 7);

    cfg.stop_after = None;
    cfg.resume = true;
    cfg.overlap = false;
    let resumed = m2disk::run::<Mp32>(&cfg, ctx);
    assert_eq!(resumed.answer, whole.answer, "residue after a mixed resume");
    assert_eq!(
        resumed.chain, whole.chain,
        "chain hash after a mixed resume"
    );
    assert_eq!(resumed.bytes_written, whole.bytes_written);
}
