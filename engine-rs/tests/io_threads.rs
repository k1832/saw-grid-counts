//! `--io-threads` must be invisible to a verifier.
//!
//! A unit is one positioned read per prefix bucket, and the reader now shares
//! those spans over `io_threads` threads instead of issuing them one at a time.
//! The claim under test is the same one `overlap` makes: this is a scheduling
//! change, so the array, the per-bucket digests, the chain, the byte ledgers,
//! the audit sample and the residue are all exactly what a one-span-at-a-time
//! reader produced. `io_threads = 1` *is* that reader, so it is the control.
//!
//! `src/m2disk.rs`'s own `a_span_longer_than_its_slab_reads_as_one_stream`
//! covers the other half of the change — a bucket bigger than one staging slab.

use std::collections::BTreeMap;
use std::path::PathBuf;

use engine_rs::{Compact, Mp61, Problem, RunConfig, RunOutcome, m2disk};

/// A run directory that removes itself.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("iothreads-{name}-{}", std::process::id()));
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

/// Everything one run publishes: the outcome, its manifest text and its whole
/// final array.
struct Published {
    out: RunOutcome<Mp61>,
    manifest: String,
    population: BTreeMap<Compact, Mp61>,
}

fn campaign(problem: Problem, n_cells: usize, io_threads: usize, overlap: bool) -> Published {
    let dir = Scratch::new(&format!(
        "{}-{n_cells}-{io_threads}-{overlap}",
        problem.tag()
    ));
    let mut cfg = RunConfig::new(n_cells, dir.0.clone());
    cfg.problem = problem;
    cfg.split = n_cells.div_ceil(2);
    // Small enough that a phase is cut into many units, so the reader really
    // does hand out span after span.
    cfg.ram_cap = 1 << 18;
    cfg.keep = true;
    cfg.io_threads = io_threads;
    cfg.overlap = overlap;
    // High enough that the sampler fires, so the two runs are also compared on
    // which units they audited.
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

fn assert_same(a: &Published, b: &Published, what: &str) {
    assert_eq!(a.manifest, b.manifest, "{what}: manifests differ");
    assert_eq!(a.out.chain, b.out.chain, "{what}: run hash");
    assert_eq!(a.out.answer, b.out.answer, "{what}: residue");
    assert_eq!(
        a.out.manifest_mac, b.out.manifest_mac,
        "{what}: manifest mac"
    );
    assert_eq!(a.out.bytes_read, b.out.bytes_read, "{what}: bytes read");
    assert_eq!(
        a.out.bytes_written, b.out.bytes_written,
        "{what}: bytes written"
    );
    assert_eq!(a.out.transitions, b.out.transitions, "{what}: transitions");
    assert_eq!(a.out.units, b.out.units, "{what}: units");
    assert_eq!(
        a.out.audited_units, b.out.audited_units,
        "{what}: audited units"
    );
    assert_eq!(
        a.out.max_unit_slots, b.out.max_unit_slots,
        "{what}: largest unit"
    );
    assert_eq!(a.population, b.population, "{what}: final array");
}

/// One reader thread and sixteen produce the same run, on every problem the
/// engine counts.
///
/// The manifest carries the phase digests, so comparing it whole is what pins
/// the per-bucket hashing: any span that reached the wrong bucket hasher, or a
/// bucket whose bytes arrived out of order, would move a `phase ... array=`
/// line and with it the chain and the mac.
///
/// `N` is chosen so each problem has something to count: `hampath` is zero by
/// parity at odd `N`, `hamcycle` at even `N`.
#[test]
fn one_reader_thread_and_sixteen_produce_the_same_run() {
    for (problem, n_cells) in [
        (Problem::Saw, 10usize),
        (Problem::HamPath, 10),
        (Problem::HamCycle, 9),
    ] {
        let serial = campaign(problem, n_cells, 1, true);
        let wide = campaign(problem, n_cells, 16, true);
        assert!(
            serial.out.units >= 20,
            "{problem:?}: {} units is too few to exercise the reader",
            serial.out.units
        );
        assert!(
            serial.out.audited_units > 0,
            "{problem:?}: the audit never fired"
        );
        let answer = serial.out.answer.expect("finished run");
        assert_ne!(
            answer,
            Mp61::default(),
            "{problem:?} at N = {n_cells} counts nothing; pick another N"
        );
        assert_same(&serial, &wide, &format!("{problem:?} N = {n_cells}"));
    }
}

/// The serial unit loop reads through the same reader, so `--no-overlap` has to
/// be checked too: it is the second call site, and the one a fleet box falls
/// back to.
#[test]
fn the_reader_is_the_same_with_and_without_the_pipeline() {
    let control = campaign(Problem::Saw, 9, 1, true);
    for (threads, overlap) in [(16usize, true), (1, false), (16, false)] {
        let got = campaign(Problem::Saw, 9, threads, overlap);
        assert_same(
            &control,
            &got,
            &format!("io_threads {threads}, overlap {overlap}"),
        );
    }
}

/// A run started before this change resumes after it.
///
/// The fleet is upgraded with `--resume`, and `io_threads = 1` is exactly what
/// the interrupted passes were reading with. Nothing in the checkpoint or the
/// manifest names the reader, so the only way this can break is if the two
/// readers disagreed about a byte — which is what the landing point tests.
#[test]
fn a_run_read_one_span_at_a_time_resumes_with_sixteen() {
    let n_cells = 9;
    let split = 4;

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
    cfg.io_threads = 1;
    cfg.stop_after = Some(7);
    assert_eq!(m2disk::run::<Mp61>(&cfg, ()).phases_done, 7);

    cfg.stop_after = None;
    cfg.resume = true;
    cfg.io_threads = 16;
    let resumed = m2disk::run::<Mp61>(&cfg, ());
    assert_eq!(resumed.answer, whole.answer, "residue after the upgrade");
    assert_eq!(resumed.chain, whole.chain, "chain hash after the upgrade");
    assert_eq!(resumed.bytes_written, whole.bytes_written);
}
