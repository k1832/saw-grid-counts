//! Gates for milestone M3, the integrity layer.
//!
//! `CLAUDE.md` §7 M3 says "tamper-injection tests must fail loudly". Every test
//! below therefore *passes by observing a failure*: it corrupts one thing and
//! checks the run, the verifier or the RNS tool dies rather than carrying the
//! corruption to an answer. The two that do not are the determinism gates —
//! auditing must not change what a run computes, or it would be an
//! instrument that perturbs its own measurement.
//!
//! The threat model is `CLAUDE.md` §6c's DEFAULT one: random hardware faults.
//! None of these checks is sound against someone who chooses the corruption,
//! and nothing here is a certificate.

use std::path::PathBuf;

use engine_rs::rns::{self, Verdict};
use engine_rs::{Fault, Mp32, Prime32, RunConfig, m2disk, m3check, manifest};

/// A run directory that removes itself.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("m3-{name}-{}", std::process::id()));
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

fn config(dir: &Scratch, n_cells: usize, split: usize, ram_cap: u64) -> RunConfig {
    let mut cfg = RunConfig::new(n_cells, dir.0.clone());
    cfg.split = split;
    cfg.ram_cap = ram_cap;
    cfg.keep = true;
    cfg
}

fn summary(dir: &Scratch) -> manifest::Summary {
    let text = std::fs::read_to_string(dir.0.join("manifest.txt")).expect("manifest");
    manifest::verify(&manifest::parse(&text).expect("mac chain")).expect("semantics")
}

/// The panic hook is process-global, so only one test may swap it at a time.
static HOOK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Runs `f`, captures the message it panics with, and asserts that it did.
///
/// The tests here provoke panics on purpose, and the default hook would fill
/// the test log with backtraces that look like failures.
fn expect_panic(f: impl FnOnce() + std::panic::UnwindSafe) -> String {
    let guard = HOOK.lock().unwrap_or_else(|e| e.into_inner());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let sink = seen.clone();
    let old = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        *sink.lock().unwrap_or_else(|e| e.into_inner()) = info.to_string();
    }));
    let out = std::panic::catch_unwind(f);
    std::panic::set_hook(old);
    let msg = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    drop(guard);
    assert!(out.is_err(), "the corruption was accepted");
    msg
}

// ---------------------------------------------------------------------------
// 1. The manifest
// ---------------------------------------------------------------------------

/// A finished run leaves a manifest that verifies, describes itself, and whose
/// ledger matches the closed form the geometry implies.
#[test]
fn a_finished_run_leaves_a_verifiable_manifest() {
    let dir = Scratch::new("manifest-ok");
    let mut cfg = config(&dir, 7, 3, 1 << 16);
    cfg.audit_rate = 0.25;
    let ctx = Prime32::from_schedule(0);
    let out = m2disk::run::<Mp32>(&cfg, ctx);

    let sum = summary(&dir);
    assert!(sum.finished);
    assert_eq!(sum.n_cells, 7);
    assert_eq!(sum.split, 3);
    assert_eq!(sum.weight, "mp32:2147483647");
    assert_eq!(sum.slot_bytes, 4);
    assert_eq!(sum.phase_digests.len(), sum.total_phases());
    assert_eq!(sum.total_phases(), out.phases_done);
    // The chain the manifest rebuilds is the one the run reported.
    assert_eq!(sum.run_chain, out.chain);
    assert_eq!(sum.manifest_mac, out.manifest_mac);
    // The ledger is a closed form of (N, split, slot width), not a measurement.
    assert_eq!(sum.bytes_written, out.bytes_written);
    assert_eq!(sum.bytes_written, sum.expected_bytes_written());
    for i in 0..sum.phase_written.len() {
        assert_eq!(
            sum.phase_written[i],
            sum.expected_phase_bytes(i),
            "phase {i} wrote something other than its family"
        );
    }
    // Audits happened, and were counted.
    assert!(sum.audited_units > 0, "no unit was audited at rate 0.25");
    assert_eq!(sum.audited_units, out.audited_units);
    assert_eq!(sum.units, out.units);
}

/// TAMPER (d): a manifest whose chain is edited fails verification, and the
/// message names the broken line.
#[test]
fn corrupting_the_manifest_chain_fails_verification() {
    let dir = Scratch::new("manifest-tamper");
    let cfg = config(&dir, 6, 3, 1 << 16);
    m2disk::run::<Mp32>(&cfg, Prime32::from_schedule(0));

    let path = dir.0.join("manifest.txt");
    let text = std::fs::read_to_string(&path).expect("manifest");
    let lines: Vec<&str> = text.lines().collect();

    // Case 1: one flipped hex digit in a phase digest.
    let target = 4;
    let mut edited = lines.clone();
    let broken = flip_a_digest(lines[target]);
    edited[target] = &broken;
    let err = manifest::parse(&(edited.join("\n") + "\n")).unwrap_err();
    assert!(err.contains("chain broken"), "{err}");

    // Case 2: a line deleted, which the chain also catches.
    let mut cut = lines.clone();
    cut.remove(3);
    let err = manifest::parse(&(cut.join("\n") + "\n")).unwrap_err();
    assert!(err.contains("chain broken"), "{err}");

    // Case 3: a digest swapped *and* the whole file re-maced, which the mac
    // chain cannot see but the run-chain replay can.
    let mut records = manifest::parse(&text).expect("parse");
    for f in &mut records[4].fields {
        if f.0 == "array" {
            f.1 = "00".repeat(32);
        }
    }
    let rebuilt = dir.0.join("rebuilt.txt");
    let mut w = manifest::ManifestWriter::create(&rebuilt);
    for r in &records {
        let fields: Vec<(&str, String)> = r
            .fields
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect();
        w.append(&r.kind, &fields);
    }
    let text2 = std::fs::read_to_string(&rebuilt).expect("rebuilt");
    let parsed = manifest::parse(&text2).expect("a re-maced file still parses");
    let err = manifest::verify(&parsed).unwrap_err();
    assert!(err.contains("chains to"), "{err}");
}

fn flip_a_digest(line: &str) -> String {
    let (body, mac) = line.rsplit_once(" mac=").expect("mac");
    let flipped: String = body
        .chars()
        .rev()
        .enumerate()
        .map(|(i, c)| if i == 0 && c != 'f' { 'f' } else { c })
        .collect::<Vec<char>>()
        .into_iter()
        .rev()
        .collect();
    format!("{flipped} mac={mac}")
}

/// A run that turned its own checks off says so in the manifest, so the
/// verifier can refuse to attest to it.
///
/// The `--inject` banner is transient stdout; the manifest is the durable
/// artifact, and a fault-injected or `--no-readback` run that read as fully
/// attested would be the one failure this whole stage exists to prevent.
#[test]
fn a_run_records_whether_its_own_checks_were_on() {
    let ctx = Prime32::from_schedule(0);

    let plain = Scratch::new("selfreport-plain");
    let mut cfg = config(&plain, 6, 3, 1 << 16);
    cfg.audit_rate = 1.0;
    m2disk::run::<Mp32>(&cfg, ctx);
    let sum = summary(&plain);
    assert!(sum.verify_reads);
    assert_eq!(sum.fault, "none");
    assert!(sum.audited_units > 0);

    let off = Scratch::new("selfreport-off");
    let mut cfg = config(&off, 6, 3, 1 << 16);
    cfg.verify_reads = false;
    cfg.audit_rate = 0.0;
    m2disk::run::<Mp32>(&cfg, ctx);
    let sum = summary(&off);
    assert!(!sum.verify_reads, "a --no-readback run claimed read-back");
    assert_eq!(sum.audited_units, 0);

    // The two runs still agree on the array, which is what makes the flags the
    // only thing distinguishing them — and hence what the verifier must read.
    assert_eq!(summary(&plain).phase_digests, sum.phase_digests);
}

/// A resume extends the manifest rather than starting a new one, and the whole
/// file — before and after the break — still verifies.
#[test]
fn a_resumed_run_leaves_one_verifiable_manifest() {
    let dir = Scratch::new("manifest-resume");
    let ctx = Prime32::from_schedule(1);
    let mut cfg = config(&dir, 8, 4, 1 << 16);
    cfg.stop_after = Some(7);
    m2disk::run::<Mp32>(&cfg, ctx);

    cfg.stop_after = None;
    cfg.resume = true;
    let out = m2disk::run::<Mp32>(&cfg, ctx);

    let sum = summary(&dir);
    assert_eq!(sum.resumes, 1);
    assert!(sum.finished);
    assert_eq!(sum.run_chain, out.chain);
    assert_eq!(sum.bytes_written, sum.expected_bytes_written());

    // And the same run without the break agrees line for line on the digests.
    let straight = Scratch::new("manifest-straight");
    m2disk::run::<Mp32>(&config(&straight, 8, 4, 1 << 16), ctx);
    assert_eq!(summary(&straight).phase_digests, sum.phase_digests);
}

/// A resume onto a manifest whose chain is already broken is refused, so a
/// damaged record is never extended into a longer damaged record.
#[test]
fn resuming_onto_a_damaged_manifest_is_refused() {
    let dir = Scratch::new("manifest-resume-damaged");
    let ctx = Prime32::from_schedule(0);
    let mut cfg = config(&dir, 6, 3, 1 << 16);
    cfg.stop_after = Some(4);
    m2disk::run::<Mp32>(&cfg, ctx);

    let path = dir.0.join("manifest.txt");
    let text = std::fs::read_to_string(&path).expect("manifest");
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    lines[3] = flip_a_digest(&lines[3]);
    std::fs::write(&path, lines.join("\n") + "\n").expect("write");

    cfg.stop_after = None;
    cfg.resume = true;
    let msg = expect_panic(move || {
        m2disk::run::<Mp32>(&cfg, ctx);
    });
    assert!(msg.contains("damaged manifest"), "{msg}");
}

// ---------------------------------------------------------------------------
// 2. Spot-check re-execution
// ---------------------------------------------------------------------------

/// Auditing must not perturb what it measures: the run hash, the residue and
/// the byte ledger are identical with audits off, part way, and at every unit.
///
/// The middle rate is 1/8 rather than the 1/64 default only because this `N`
/// has too few units for 1/64 to reliably sample one; the property under test
/// is the same.
#[test]
fn audits_do_not_change_the_result() {
    let ctx = Prime32::from_schedule(2);
    let mut seen = Vec::new();
    for (i, rate) in [0.0f64, 0.125, 1.0].into_iter().enumerate() {
        let dir = Scratch::new(&format!("audit-det-{i}"));
        let mut cfg = config(&dir, 9, 4, 1 << 16);
        cfg.audit_rate = rate;
        let out = m2disk::run::<Mp32>(&cfg, ctx);
        seen.push((
            out.chain,
            out.answer.expect("finished"),
            out.bytes_written,
            out.transitions,
            out.audited_units,
            out.units,
        ));
    }
    assert_eq!(seen[0].0, seen[1].0, "run hash moved at rate 1/8");
    assert_eq!(seen[0].0, seen[2].0, "run hash moved at rate 1");
    assert_eq!(seen[0].1, seen[1].1);
    assert_eq!(seen[0].1, seen[2].1);
    assert_eq!(seen[0].2, seen[2].2, "the ledger counted audit writes");
    assert_eq!(
        seen[0].3, seen[2].3,
        "the ledger counted the audit's transitions"
    );
    assert_eq!(seen[0].4, 0, "rate 0 audited something");
    assert_eq!(seen[2].4, seen[2].5, "rate 1 skipped a unit");
    assert!(seen[1].4 > 0, "rate 1/8 audited nothing at this size");
    assert!(seen[1].4 < seen[1].5, "rate 1/8 audited everything");
}

/// The sample is a function of the seed alone: same seed, same units; a
/// different seed picks a different set.
#[test]
fn the_audit_sample_is_reproducible_from_its_seed() {
    let ctx = Prime32::from_schedule(0);
    let mut counts = Vec::new();
    for seed in [7u64, 7, 12345] {
        let dir = Scratch::new(&format!("audit-seed-{seed}-{}", counts.len()));
        let mut cfg = config(&dir, 8, 4, 1 << 16);
        cfg.audit_rate = 0.25;
        cfg.audit_seed = seed;
        let out = m2disk::run::<Mp32>(&cfg, ctx);
        let text = std::fs::read_to_string(dir.0.join("manifest.txt")).expect("manifest");
        let per_phase: Vec<u64> = manifest::parse(&text)
            .expect("parse")
            .iter()
            .filter(|r| r.kind == "phase")
            .map(|r| r.num("audited").expect("audited"))
            .collect();
        counts.push((per_phase, out.audited_units));
    }
    assert_eq!(counts[0], counts[1], "the same seed picked different units");
    assert_ne!(
        counts[0].0, counts[2].0,
        "two seeds picked exactly the same units in every phase"
    );
}

/// TAMPER (e): a simulated transient fault in the second execution of an
/// audited unit aborts the run, naming the unit.
#[test]
fn a_compute_fault_during_an_audited_unit_aborts() {
    let dir = Scratch::new("audit-fault");
    let mut cfg = config(&dir, 7, 3, 1 << 16);
    cfg.audit_rate = 1.0;
    cfg.fault = Some(Fault::AuditReplay);
    let msg = expect_panic(move || {
        m2disk::run::<Mp32>(&cfg, Prime32::from_schedule(0));
    });
    assert!(msg.contains("AUDIT FAILURE"), "{msg}");
    assert!(
        msg.contains("unit 0"),
        "the abort did not name the unit: {msg}"
    );
    assert!(
        msg.contains("compute fault"),
        "the abort did not say what it means: {msg}"
    );
    // And the run stopped where it failed: nothing was committed for that phase.
    let text = std::fs::read_to_string(dir.0.join("manifest.txt")).expect("manifest");
    let phases = manifest::parse(&text)
        .expect("parse")
        .iter()
        .filter(|r| r.kind == "phase")
        .count();
    assert_eq!(phases, 0, "a phase was committed despite the audit failing");
}

// ---------------------------------------------------------------------------
// 3. Read-back digests
// ---------------------------------------------------------------------------

/// TAMPER (b): a bit flipped in an array file *between* the phase that wrote it
/// and the phase that reads it is caught by the read-back digest, mid-run.
///
/// This is the check the write-side chain cannot make: the chain binds the
/// bytes that left RAM, and says nothing about what comes back off the disk.
///
/// Both parities are injected, and that is not padding. The run alternates
/// between two array files — an even phase reads `arr0` and writes `arr1`, an
/// odd phase the reverse — and the read-back digest, the hashers it compares
/// and the buffer it fills are all reached through that swap. A check wired up
/// on one side only would pass a suite that flipped a bit on one side only.
#[test]
fn a_bit_flipped_in_a_written_array_aborts_the_next_phase() {
    // (phase whose output is corrupted, phase that must catch it, what must
    // have been committed by then).
    for (injected, consumer) in [(3usize, 4usize), (4, 5)] {
        let dir = Scratch::new(&format!("readback-{injected}"));
        let mut cfg = config(&dir, 7, 3, 1 << 16);
        cfg.fault = Some(Fault::WrittenBit { phase: injected });
        let msg = expect_panic(move || {
            m2disk::run::<Mp32>(&cfg, Prime32::from_schedule(0));
        });
        assert!(msg.contains("INTEGRITY FAILURE"), "{msg}");
        assert!(
            msg.contains(&format!("phase {consumer} read")),
            "phase {consumer} did not report the flip: {msg}"
        );

        // Everything up to the injected phase was committed; the consumer died
        // before committing anything.
        let text = std::fs::read_to_string(dir.0.join("manifest.txt")).expect("manifest");
        let recs = manifest::parse(&text).expect("parse");
        let phases: Vec<u64> = recs
            .iter()
            .filter(|r| r.kind == "phase")
            .map(|r| r.num("index").expect("index"))
            .collect();
        assert_eq!(phases, (0..=injected as u64).collect::<Vec<_>>());
    }
}

/// The same corruption is invisible without the read-back check — which is
/// what makes the check worth its cost, and is stated here rather than assumed.
#[test]
fn without_the_read_back_check_the_same_flip_is_not_caught_by_the_chain() {
    let ctx = Prime32::from_schedule(0);
    let clean = Scratch::new("readback-clean");
    let want = m2disk::run::<Mp32>(&config(&clean, 7, 3, 1 << 16), ctx);

    let dir = Scratch::new("readback-off");
    let mut cfg = config(&dir, 7, 3, 1 << 16);
    cfg.verify_reads = false;
    cfg.fault = Some(Fault::WrittenBit { phase: 3 });
    let out = m2disk::run::<Mp32>(&cfg, ctx);
    // The run finishes, and produces a *different* answer and chain than the
    // clean run — with nothing to say so.
    assert_eq!(out.phases_done, want.phases_done);
    assert_ne!(
        out.answer, want.answer,
        "the injected flip did not reach the answer, so this test proves nothing"
    );
    assert_ne!(out.chain, want.chain);
}

/// The array digest a verifier recomputes from `arr0.bin` is the one the last
/// phase committed to — TAMPER, final-artifact half: flip a bit and it is not.
#[test]
fn the_final_array_digest_matches_the_manifest_and_notices_a_flip() {
    let dir = Scratch::new("final-array");
    let cfg = config(&dir, 7, 3, 1 << 16);
    m2disk::run::<Mp32>(&cfg, Prime32::from_schedule(0));
    let sum = summary(&dir);
    let path = dir.0.join("arr0.bin");

    let got =
        engine_rs::array_file_digest(&path, sum.problem, sum.n_cells, sum.split, sum.slot_bytes)
            .expect("digest");
    assert_eq!(&got, sum.phase_digests.last().expect("phases"));

    let mut bytes = std::fs::read(&path).expect("read");
    let at = bytes.len() / 2;
    bytes[at] ^= 1;
    std::fs::write(&path, &bytes).expect("write");
    let after =
        engine_rs::array_file_digest(&path, sum.problem, sum.n_cells, sum.split, sum.slot_bytes)
            .expect("digest");
    assert_ne!(after, got, "one flipped bit left the digest unchanged");
}

// ---------------------------------------------------------------------------
// 4. RNS
// ---------------------------------------------------------------------------

/// TAMPER (c): the engine's own residues for a small `N`, plus enough
/// b-file-derived ones to be redundant, verify — and one corrupted entry is
/// located and corrected.
///
/// `a(11)` (`N = 10` cells) is 25 digits, so five 31-bit primes carry it and
/// two more make the set redundant.
#[test]
fn engine_residues_verify_and_a_corrupt_one_is_located() {
    let want = rns::Big::from_dec_str("1568758030464750013214100").expect("b-file a(11)");
    let mut set = rns::RnsSet::default();
    for i in 0..7usize {
        let ctx = Prime32::from_schedule(i);
        let dir = Scratch::new(&format!("rns-{i}"));
        let mut cfg = config(&dir, 10, 5, 1 << 18);
        cfg.keep = false;
        let out = m2disk::run::<Mp32>(&cfg, ctx).answer.expect("finished");
        set.residues.push(rns::Residue {
            prime: u64::from(ctx.value()),
            value: u64::from(out.value()),
            label: format!("m2run-N10-p{i}"),
        });
    }

    match set.check().expect("valid set") {
        Verdict::Consistent { value } => assert_eq!(value, want, "CRT of the engine's residues"),
        other => panic!("the engine's own residues disagree: {other:?}"),
    }

    for idx in [0usize, 3, 6] {
        let mut bad = set.clone();
        bad.residues[idx].value = (bad.residues[idx].value + 1) % bad.residues[idx].prime;
        match bad.check().expect("valid set") {
            Verdict::Located {
                index,
                found,
                expected,
                value,
                ..
            } => {
                assert_eq!(index, idx);
                assert_eq!(expected, set.residues[idx].value);
                assert_eq!(
                    found,
                    (set.residues[idx].value + 1) % set.residues[idx].prime
                );
                assert_eq!(value, want, "the corrected value");
            }
            other => panic!("corrupting residue {idx} gave {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// 5. The verifier, against real run directories
// ---------------------------------------------------------------------------

/// Writes the residue file exactly as `bin/m2run` does, since the library does
/// not: one `<prime> <residue> <label>` line per lane.
fn write_residues(dir: &Scratch, lines: &[(u64, u64)]) -> PathBuf {
    let mut body = String::from("# residues\n");
    for (p, v) in lines {
        body.push_str(&format!("{p} {v} m2run-test\n"));
    }
    let path = dir.0.join("residues.txt");
    std::fs::write(&path, body).expect("residue file");
    path
}

fn verify_dir(dir: &Scratch) -> (m3check::Report, i32) {
    let mut rep = m3check::Report::new();
    let code = m3check::verify(&dir.0, None, true, &mut rep);
    (rep, code)
}

fn check_detail(rep: &m3check::Report, name: &str) -> (bool, String) {
    let c = rep
        .checks
        .iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no {name} check"));
    (c.ok, c.detail.clone())
}

/// The verifier attests to a real run of the real engine, end to end, inside
/// `cargo test` — every check green against artifacts nothing synthesised.
#[test]
fn the_verifier_attests_to_a_real_run() {
    let dir = Scratch::new("verify-real");
    let ctx = Prime32::from_schedule(0);
    let mut cfg = config(&dir, 7, 3, 1 << 16);
    cfg.audit_rate = 0.25;
    let out = m2disk::run::<Mp32>(&cfg, ctx).answer.expect("finished");
    write_residues(&dir, &[(u64::from(ctx.value()), u64::from(out.value()))]);

    let (rep, code) = verify_dir(&dir);
    assert_eq!(code, 0, "{:?}", rep.checks);
    assert_eq!(rep.failed(), 0);
    assert_eq!(rep.warned(), 0, "an audited run warned about coverage");
    assert!(check_detail(&rep, "audit sample").0);
    assert!(check_detail(&rep, "residue binding").0);
    assert!(check_detail(&rep, "final array digest").0);
}

/// The per-phase `audited=` counts of a real run are exactly what the sampler
/// redraws from the seed the manifest records — the claim the verifier's audit
/// check rests on, checked against the engine rather than against itself.
#[test]
fn the_audit_counts_of_a_real_run_are_recomputable_from_the_manifest() {
    let dir = Scratch::new("audit-recompute");
    let mut cfg = config(&dir, 8, 4, 1 << 16);
    cfg.audit_rate = 0.25;
    cfg.audit_seed = 12345;
    let out = m2disk::run::<Mp32>(&cfg, Prime32::from_schedule(1));

    let sum = summary(&dir);
    assert_eq!(sum.audit_records.len(), sum.total_phases());
    let mut total = 0u64;
    for r in &sum.audit_records {
        let want = m2disk::expected_audited_units(sum.audit_rate, sum.audit_seed, r.index, r.units);
        assert_eq!(
            r.audited, want,
            "phase {} recorded {} audits, the seed draws {want}",
            r.index, r.audited
        );
        total += want;
    }
    assert_eq!(total, out.audited_units);
    assert!(total > 0 && total < sum.units, "a vacuous sample: {total}");
}

/// A1: an inflated `audited=` count — the cheapest way to dress an unaudited
/// run up as a covered one — is caught, even though the manifest was re-`mac`ed
/// and every other check still passes.
#[test]
fn an_inflated_audit_count_in_a_real_manifest_is_caught() {
    let dir = Scratch::new("audit-inflated");
    let ctx = Prime32::from_schedule(0);
    let mut cfg = config(&dir, 7, 3, 1 << 16);
    cfg.audit_rate = 0.25;
    let out = m2disk::run::<Mp32>(&cfg, ctx).answer.expect("finished");
    write_residues(&dir, &[(u64::from(ctx.value()), u64::from(out.value()))]);

    let path = dir.0.join("manifest.txt");
    let text = std::fs::read_to_string(&path).expect("manifest");
    let mut records = manifest::parse(&text).expect("parse");
    let phase = records
        .iter_mut()
        .find(|r| r.kind == "phase" && r.get("index") == Some("2"))
        .expect("phase 2");
    let claimed: u64 = phase.get("units").expect("units").parse().expect("number");
    for f in &mut phase.fields {
        if f.0 == "audited" {
            f.1 = claimed.to_string();
        }
    }
    remac(&path, &records);

    let (rep, code) = verify_dir(&dir);
    assert_eq!(code, 1);
    let (ok, detail) = check_detail(&rep, "audit sample");
    assert!(!ok, "the inflated count was accepted");
    assert!(detail.contains("phase 2 claims"), "{detail}");
    // And it really is the *only* thing that noticed: a re-mac'd manifest is
    // internally consistent, which is what makes this check load-bearing.
    assert_eq!(rep.failed(), 1, "{:?}", rep.checks);
}

/// M1: `residues.txt` sits outside the `mac` chain, so an edit to it leaves
/// every hash check green. The binding to the manifest's own `residue=` is
/// what catches it.
#[test]
fn a_residue_file_edited_after_the_run_is_caught() {
    let dir = Scratch::new("residue-edited");
    let ctx = Prime32::from_schedule(0);
    let cfg = config(&dir, 7, 3, 1 << 16);
    let out = m2disk::run::<Mp32>(&cfg, ctx).answer.expect("finished");
    let p = u64::from(ctx.value());
    let path = write_residues(&dir, &[(p, u64::from(out.value()))]);

    // Green as written.
    assert_eq!(verify_dir(&dir).1, 0);

    // One digit changed in a file the chain does not cover.
    let bad = (u64::from(out.value()) + 1) % p;
    std::fs::write(&path, format!("# residues\n{p} {bad} m2run-test\n")).expect("write");
    let (rep, code) = verify_dir(&dir);
    assert_eq!(code, 1);
    let (ok, detail) = check_detail(&rep, "residue binding");
    assert!(!ok, "the edited residue file was accepted");
    assert!(detail.contains(&bad.to_string()), "{detail}");
    assert_eq!(rep.failed(), 1, "only the binding should notice");

    // A file that names some other pass's prime does not bind this run either.
    std::fs::write(&path, "# residues\n2147483629 7 other-pass\n").expect("write");
    let (rep, code) = verify_dir(&dir);
    assert_eq!(code, 1);
    assert!(
        check_detail(&rep, "residue binding")
            .1
            .contains("no entry under that prime")
    );
}

/// A3: a run that asked for no audits is *consistent* but not *covered*, and
/// the verdict has to disclose that rather than read like an audited run's.
/// The exit status is unchanged — this is disclosure, not a new failure.
#[test]
fn an_unaudited_real_run_attests_with_a_warning() {
    let dir = Scratch::new("verify-unaudited");
    let mut cfg = config(&dir, 6, 3, 1 << 16);
    cfg.audit_rate = 0.0;
    m2disk::run::<Mp32>(&cfg, Prime32::from_schedule(0));

    let (rep, code) = verify_dir(&dir);
    assert_eq!(code, 0, "the policy still passes an unaudited run");
    assert_eq!(rep.failed(), 0);
    assert_eq!(rep.warned(), 1);
    let v = rep.verdict();
    assert!(v.contains("NOT FULLY COVERED"), "{v}");
}

/// Rewrites a manifest from parsed records, re-`mac`ing every line — what a
/// tamperer who understood the chain would do.
fn remac(path: &PathBuf, records: &[manifest::Record]) {
    let mut w = manifest::ManifestWriter::create(path);
    for r in records {
        let fields: Vec<(&str, String)> = r
            .fields
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect();
        w.append(&r.kind, &fields);
    }
}

/// The residue file a run leaves behind says what the run computed.
#[test]
fn a_run_writes_its_residues_where_the_tools_look() {
    let dir = Scratch::new("residue-file");
    let ctx = Prime32::from_schedule(0);
    let cfg = config(&dir, 6, 3, 1 << 16);
    let out = m2disk::run::<Mp32>(&cfg, ctx).answer.expect("finished");
    // `m2run` writes the file; the library does not, so build it the way the
    // binary does and check the format the tools parse.
    let body = format!("# a(7)\n{} {} m2run\n", ctx.value(), out.value());
    let set = rns::parse_residue_file(&body).expect("parses");
    assert_eq!(set.residues.len(), 1);
    assert_eq!(set.residues[0].prime, u64::from(ctx.value()));
    assert_eq!(set.residues[0].value, u64::from(out.value()));
}
