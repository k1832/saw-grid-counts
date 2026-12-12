//! Page-aligned array writes must be invisible to a verifier.
//!
//! The writer holds back the last partial page of each prefix bucket and lets
//! that bucket's next span complete it, so a span's ragged ends stop costing
//! the kernel a read-modify-write (`src/m2disk.rs`, `SpanWriter`). Every byte
//! still lands where it always did and each is written exactly once, so this is
//! the same claim `--io-threads` and `overlap` make: the array, the per-bucket
//! digests, the chain, the byte ledgers, the audit sample and the residue are
//! what the span-at-a-time writer produced.
//!
//! `src/m2disk.rs`'s own writer tests cover the shapes a span can have — under
//! a page, ending exactly on a page boundary, empty, larger than the staging
//! slab, in a bucket that starts mid-page, in a bucket with no bytes at all.
//! This file covers the whole engine on top of them.

use std::collections::BTreeMap;
use std::path::PathBuf;

use engine_rs::{
    Compact, Epilogue, Indexer, Mp32, Mp61, Prime32, Problem, RunConfig, RunOutcome, Weight,
    m2disk, manifest, sweep2_with_hook_ctx,
};

/// A run directory that removes itself.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("aligned-{name}-{}", std::process::id()));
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

/// The in-RAM sweep's answer and final population, which the disk engine has to
/// reproduce whatever it does with its file offsets.
fn reference<W: Weight + Send + Sync>(
    n_cells: usize,
    problem: Problem,
    ctx: W::Ctx,
) -> (W, BTreeMap<Compact, W>) {
    let mut population = BTreeMap::new();
    let plan_len = 2 * (n_cells + 1) * n_cells;
    let res = sweep2_with_hook_ctx::<W>(
        n_cells,
        problem,
        Epilogue::Deferred,
        ctx,
        |k, ix: &Indexer, w: &[W], _| {
            if k == plan_len {
                let zero = W::default();
                let mut out = BTreeMap::new();
                ix.for_each(|rank, st| {
                    let v = &w[rank as usize];
                    if *v != zero {
                        out.insert(st, v.clone());
                    }
                });
                population = out;
            }
        },
    );
    (res.acc, population)
}

struct Published {
    out: RunOutcome<Mp61>,
    manifest: String,
    population: BTreeMap<Compact, Mp61>,
}

fn campaign(problem: Problem, n_cells: usize, overlap: bool) -> Published {
    let dir = Scratch::new(&format!("{}-{n_cells}-{overlap}", problem.tag()));
    let mut cfg = RunConfig::new(n_cells, dir.0.clone());
    cfg.problem = problem;
    cfg.split = n_cells.div_ceil(2);
    // Small enough that a phase is cut into many units, so a bucket's spans are
    // short and the carry is exercised on every one of them.
    cfg.ram_cap = 1 << 18;
    cfg.keep = true;
    cfg.overlap = overlap;
    cfg.audit_rate = 0.25;
    let out = m2disk::run::<Mp61>(&cfg, ());
    let manifest = std::fs::read_to_string(&out.manifest).expect("manifest");
    let population = m2disk::final_population::<Mp61>(&cfg, ());
    Published {
        out,
        manifest,
        population,
    }
}

/// The pipeline and the serial loop are the writer's two call sites, and each
/// has to land on the in-RAM sweep's array and on the other's manifest.
#[test]
fn the_aligned_writer_matches_the_in_ram_sweep_on_every_problem() {
    // `N` is chosen so each problem has something to count: `hampath` is zero
    // by parity at odd `N`, `hamcycle` at even `N`.
    for (problem, n_cells) in [
        (Problem::Saw, 10usize),
        (Problem::HamPath, 10),
        (Problem::HamCycle, 9),
    ] {
        let (want, want_pop) = reference::<Mp61>(n_cells, problem, ());
        assert_ne!(
            want,
            Mp61::default(),
            "{problem:?} at N = {n_cells} counts nothing; pick another N"
        );
        let piped = campaign(problem, n_cells, true);
        let serial = campaign(problem, n_cells, false);
        assert!(
            piped.out.units >= 20,
            "{problem:?}: {} units is too few to exercise the carry",
            piped.out.units
        );
        for got in [&piped, &serial] {
            assert_eq!(got.out.answer, Some(want), "{problem:?}: residue");
            assert_eq!(got.population, want_pop, "{problem:?}: final array");
        }
        // The manifest carries every phase digest, so comparing it whole is
        // what pins the per-bucket hashing across the two call sites.
        assert_eq!(piped.manifest, serial.manifest, "{problem:?}: manifest");
        assert_eq!(
            piped.out.bytes_written, serial.out.bytes_written,
            "{problem:?}: byte ledger"
        );
        assert_eq!(piped.out.chain, serial.out.chain, "{problem:?}: run hash");
    }
}

/// The array files, byte for byte, as the span-at-a-time writer left them.
///
/// The two digests are of the `arr0.bin` and `arr1.bin` a build from before the
/// alignment change produced for exactly this configuration; the files were
/// byte-compared between the two builds when it landed. `bytes_written` is
/// pinned with them because the ledger counts span bytes, not `pwrite` calls,
/// and must not follow the writes around.
#[test]
fn the_kept_arrays_are_the_bytes_the_unaligned_writer_produced() {
    const ARR0: &str = "5e2b87a40c5486a0c47770798b2b2d4de4e57241bbc44dce64a8a73392dd3152";
    const ARR1: &str = "d4497d74434d7a3a76f14f10d27ed740a4770b41862916d5ec53a08009abb426";
    let dir = Scratch::new("bytes-n14");
    let mut cfg = RunConfig::new(14, dir.0.clone());
    cfg.split = 7;
    cfg.ram_cap = 4 << 20;
    cfg.keep = true;
    cfg.audit_rate = 0.25;
    let ctx = Prime32::from_schedule(1);
    let out = m2disk::run::<Mp32>(&cfg, ctx);
    assert_eq!(out.phases_done, 30);
    assert_eq!(out.bytes_written, 76_963_680, "byte ledger");
    for (name, want) in [("arr0.bin", ARR0), ("arr1.bin", ARR1)] {
        let bytes = std::fs::read(dir.0.join(name)).expect("kept array");
        let got = manifest::hex32(blake3::hash(&bytes).as_bytes());
        assert_eq!(got, want, "{name}");
    }
}

/// A pass interrupted under the old writer resumes under the new one.
///
/// The fleet is upgraded with `--resume`, so the two writers meet inside one
/// run directory. Nothing in the checkpoint or the manifest names the writer,
/// and the carries never outlive a phase — they are flushed before the phase
/// `fsync`s, hashes and checkpoints — so an interrupted phase leaves the same
/// state either way: a torn output file that the resume ignores and rewrites
/// from the checkpointed input.
#[test]
fn a_run_stopped_mid_campaign_resumes_onto_the_same_chain() {
    let (n_cells, split) = (9usize, 4);

    let whole_dir = Scratch::new("resume-whole");
    let mut whole_cfg = RunConfig::new(n_cells, whole_dir.0.clone());
    whole_cfg.split = split;
    whole_cfg.ram_cap = 1 << 16;
    whole_cfg.keep = true;
    let whole = m2disk::run::<Mp61>(&whole_cfg, ());

    let part_dir = Scratch::new("resume-part");
    let mut cfg = RunConfig::new(n_cells, part_dir.0.clone());
    cfg.split = split;
    cfg.ram_cap = 1 << 16;
    cfg.keep = true;
    cfg.stop_after = Some(7);
    assert_eq!(m2disk::run::<Mp61>(&cfg, ()).phases_done, 7);

    cfg.stop_after = None;
    cfg.resume = true;
    let resumed = m2disk::run::<Mp61>(&cfg, ());
    assert_eq!(resumed.answer, whole.answer, "residue after the resume");
    assert_eq!(resumed.chain, whole.chain, "chain hash after the resume");
    assert_eq!(resumed.bytes_written, whole.bytes_written, "byte ledger");
    assert_eq!(
        m2disk::final_population::<Mp61>(&cfg, ()),
        m2disk::final_population::<Mp61>(&whole_cfg, ()),
        "final array after the resume"
    );
}
