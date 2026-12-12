//! Milestone M3, component 5: the checks the verifier runs.
//!
//! `bin/m3verify` is the command-line skin over this module: it parses flags,
//! prints what [`verify`] fills in, and exits on [`Report::failed`]. The checks
//! themselves live here so they are reachable from `cargo test` — the shell
//! demo (`tools/m3_demo.sh`) is the end-to-end gate, but a gate that only ever
//! runs by hand is not a regression test.
//!
//! One question is answered: *is this run's own record internally consistent,
//! and does it describe the artifacts that are actually there?* — in seconds
//! rather than in the hours the run took.
//!
//! What is checked:
//!
//! 1. **the manifest's own chain**, line by line: every line's `mac` must be
//!    BLAKE3 over the previous line's `mac` and this line's text, so one edited
//!    byte anywhere invalidates everything after it;
//! 2. **the run chain**, re-derived from the per-phase array digests the
//!    manifest records — a manifest whose digests were swapped and re-`mac`ed
//!    still fails here;
//! 3. **the run's self-report**: finished, no injected fault, read-back on, and
//!    a non-empty audit sample;
//! 4. **the audit sample itself**, redrawn from `(audit_seed, phase, units)`,
//!    because a per-phase `audited=` count is otherwise a number the run wrote
//!    about itself;
//! 5. **the geometry**, recomputed from `N` and the split column alone: the
//!    manifest's claimed array sizes must be the ones [`crate::Layout`] derives;
//! 6. **the ledger**, against its closed form: a row writes each family once,
//!    so a whole run writes `(N+1) * (slots + bp_slots) * slot_bytes` bytes, and
//!    each phase writes the family it lands in;
//! 7. **the final array**, when the run kept it: `arr0.bin` must hash to the
//!    digest the last phase committed to;
//! 8. **the residues**, when a residue file is there: consistent under
//!    [`crate::rns`], and — the file being outside the `mac` chain — *bound* to
//!    the residue the manifest's own final record commits to.
//!
//! This is `CLAUDE.md` §6c's DEFAULT integrity layer, whose threat model is
//! random hardware faults. A verdict here is not a certificate and the run is
//! not "certified": everything checked is a hash the prover also computed, so a
//! prover who wanted to lie could. What it rules out is the run having drifted
//! — silently, on consumer hardware, over weeks — from what it says it did.

use std::path::Path;

use crate::engine2::Problem;
use crate::manifest::{self, Summary, hex32};
use crate::rns::{self, RnsSet, Verdict};
use crate::{ChunkTables, DiskWeight, Layout, Mp32, array_file_digest};

/// One line of the verifier's output.
#[derive(Clone, Debug)]
pub struct Check {
    pub ok: bool,
    /// A check that passed but that the top-line verdict must not hide: a run
    /// nothing actually audited is *consistent*, and it is not *covered*.
    pub warn: bool,
    pub name: String,
    pub detail: String,
}

/// Everything `m3verify` prints: a header of run parameters, then the checks.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub header: Vec<(String, String)>,
    pub checks: Vec<Check>,
}

impl Report {
    pub fn new() -> Self {
        Report::default()
    }

    fn head(&mut self, name: &str, value: impl Into<String>) {
        self.header.push((name.to_string(), value.into()));
    }

    pub fn pass(&mut self, name: &str, detail: impl Into<String>) {
        self.check(name, true, detail);
    }

    pub fn fail(&mut self, name: &str, detail: impl Into<String>) {
        self.check(name, false, detail);
    }

    pub fn check(&mut self, name: &str, ok: bool, detail: impl Into<String>) {
        self.checks.push(Check {
            ok,
            warn: false,
            name: name.to_string(),
            detail: detail.into(),
        });
    }

    /// A check that passes under the current policy but that the reader has to
    /// be told about anyway.
    pub fn warn(&mut self, name: &str, detail: impl Into<String>) {
        self.checks.push(Check {
            ok: true,
            warn: true,
            name: name.to_string(),
            detail: detail.into(),
        });
    }

    pub fn failed(&self) -> usize {
        self.checks.iter().filter(|c| !c.ok).count()
    }

    pub fn warned(&self) -> usize {
        self.checks.iter().filter(|c| c.warn && c.ok).count()
    }

    /// The marker each line gets: `ok`, `!!` for a failure, `??` for a pass
    /// that carries a warning.
    pub fn marker(c: &Check) -> &'static str {
        match (c.ok, c.warn) {
            (false, _) => "!!",
            (true, true) => "??",
            (true, false) => "ok",
        }
    }

    /// The closing paragraph, which must not read the same for a run nothing
    /// audited as for one that was audited throughout.
    pub fn verdict(&self) -> String {
        if self.failed() != 0 {
            return "VERDICT: FAILED. Do not use this run's residue.".to_string();
        }
        let warnings: Vec<&Check> = self.checks.iter().filter(|c| c.warn).collect();
        let mut out = if warnings.is_empty() {
            "VERDICT: the run's record is internally consistent and matches the \
             artifacts\n         on disk."
                .to_string()
        } else {
            let mut out = String::from(
                "VERDICT: consistent, BUT NOT FULLY COVERED. The record matches the \
                 artifacts\n         on disk, and a mechanism that should have covered \
                 it did not run:",
            );
            for c in warnings {
                out.push_str(&format!("\n           - {}: {}", c.name, c.detail));
            }
            out
        };
        out.push_str(
            "\n         This is a hardware-fault integrity check, not a certificate: \
             it\n         binds arrays, not correctness, and a prover who wanted to lie \
             could.",
        );
        out
    }
}

/// Runs every check against a run directory, filling `rep`; returns the exit
/// status `m3verify` should carry.
pub fn verify(dir: &Path, residues: Option<&Path>, check_array: bool, rep: &mut Report) -> i32 {
    rep.head("run directory", dir.display().to_string());

    let mpath = dir.join("manifest.txt");
    let text = match std::fs::read_to_string(&mpath) {
        Ok(t) => t,
        Err(e) => {
            rep.fail("manifest present", format!("{}: {e}", mpath.display()));
            return 1;
        }
    };
    let records = match manifest::parse(&text) {
        Ok(r) => {
            rep.pass(
                "manifest mac chain",
                format!("{} records, every line's mac verified", r.len()),
            );
            r
        }
        Err(e) => {
            rep.fail("manifest mac chain", e);
            return 1;
        }
    };
    let sum = match manifest::verify(&records) {
        Ok(s) => {
            rep.pass(
                "run hash chain",
                format!(
                    "{} phases chain to {}",
                    s.phase_digests.len(),
                    hex32(&s.run_chain)
                ),
            );
            s
        }
        Err(e) => {
            rep.fail("run hash chain", e);
            return 1;
        }
    };

    rep.head("problem", problem_line(&sum));
    rep.head("N", format!("{} cells", sum.n_cells));
    rep.head("split column", sum.split.to_string());
    rep.head("arithmetic", sum.weight.clone());
    rep.head("code", sum.code.replace('+', " "));
    if sum.code_versions.len() > 1 {
        rep.warn(
            "code version",
            format!(
                "the binary changed mid-run: {} distinct code= values ({})",
                sum.code_versions.len(),
                sum.code_versions.join(" -> ").replace('+', " ")
            ),
        );
    }
    rep.head(
        "audits",
        format!(
            "rate {}, seed {}, {} of {} units recomputed",
            sum.audit_rate, sum.audit_seed, sum.audited_units, sum.units
        ),
    );
    rep.head("resumes", sum.resumes.to_string());
    rep.head("manifest mac", hex32(&sum.manifest_mac));

    rep.check(
        "run finished",
        sum.finished && sum.phase_digests.len() == sum.total_phases(),
        format!(
            "{} of {} phases, final record {}",
            sum.phase_digests.len(),
            sum.total_phases(),
            if sum.finished { "present" } else { "MISSING" }
        ),
    );
    // A run that turned its own checks off, or deliberately corrupted itself,
    // must not attest. The `--inject` banner is transient stdout; the manifest
    // is the durable artifact, so this is where it has to be caught.
    rep.check(
        "no fault injected",
        sum.fault == "none",
        if sum.fault == "none" {
            "the run declares no deliberate corruption".to_string()
        } else {
            format!("THIS RUN WAS DELIBERATELY CORRUPTED: fault={}", sum.fault)
        },
    );
    rep.check(
        "read-back digests",
        sum.verify_reads,
        if sum.verify_reads {
            "each phase re-derived the digest of the array it read".to_string()
        } else {
            "run with --no-readback: nothing checked the arrays between phases".to_string()
        },
    );
    audit_coverage(&sum, rep);
    audit_sample(&sum, rep);

    // Geometry, recomputed rather than believed.
    let n = sum.n_cells + 1;
    let j = if sum.split == 0 { n / 2 } else { sum.split };
    let slot_bytes = Mp32::tag_bytes(&sum.weight).unwrap_or(0);
    if slot_bytes == 0 || slot_bytes != sum.slot_bytes {
        rep.fail(
            "weight tag",
            format!(
                "{} implies {slot_bytes} B a slot, manifest says {}",
                sum.weight, sum.slot_bytes
            ),
        );
        return 1;
    }
    let tabs = ChunkTables::new(n, sum.problem.h0());
    let lay_none = Layout::new(&tabs, j, None);
    let lay_bpj = Layout::new(&tabs, j, Some(j));
    rep.check(
        "array geometry",
        lay_none.total == sum.slots && lay_bpj.total == sum.bp_slots,
        format!(
            "{} + {} slots recomputed from (N = {}, split {j})",
            lay_none.total, lay_bpj.total, sum.n_cells
        ),
    );

    // The ledger, against its closed form.
    let want_total = sum.expected_bytes_written();
    rep.check(
        "ledger total",
        sum.bytes_written == want_total,
        format!(
            "{} B written; closed form {} * ({} + {}) * {} = {} B",
            sum.bytes_written, n, sum.slots, sum.bp_slots, sum.slot_bytes, want_total
        ),
    );
    let bad: Vec<usize> = (0..sum.phase_written.len())
        .filter(|&i| sum.phase_written[i] != sum.expected_phase_bytes(i))
        .collect();
    rep.check(
        "ledger per phase",
        bad.is_empty(),
        if bad.is_empty() {
            format!(
                "every phase wrote its family exactly once ({} B on A, {} B on B)",
                sum.expected_phase_bytes(0),
                sum.expected_phase_bytes(1)
            )
        } else {
            format!("phases {bad:?} wrote something other than their family")
        },
    );

    // The final array, if it was kept.
    let arr0 = dir.join("arr0.bin");
    if check_array && arr0.exists() {
        match (
            sum.phase_digests.last(),
            array_file_digest(&arr0, sum.problem, sum.n_cells, j, slot_bytes),
        ) {
            (Some(want), Ok(got)) => rep.check(
                "final array digest",
                got == *want,
                format!("arr0.bin hashes to {}", hex32(&got)),
            ),
            (_, Err(e)) => rep.fail("final array digest", e),
            (None, _) => rep.fail("final array digest", "no phase digests to compare with"),
        }
    } else {
        rep.check(
            "final array digest",
            true,
            if check_array {
                "skipped: the run did not keep its arrays (--keep)".to_string()
            } else {
                "skipped: --no-array".to_string()
            },
        );
    }

    residue_checks(&sum, dir, residues, rep);

    i32::from(rep.failed() != 0)
}

/// The sequence and index this run's `N` names.
///
/// The indexing traps are per problem and each has cost time before: A007764 is
/// indexed by vertices per side (`N + 1`), A121788 by cells (`N`), and A003763
/// by half the vertices per side, so it exists only at odd `N`.
fn problem_line(sum: &Summary) -> String {
    let n_cells = sum.n_cells;
    match sum.problem {
        Problem::Saw => format!(
            "saw, corner-to-corner self-avoiding paths (OEIS a({}))",
            n_cells + 1
        ),
        Problem::HamPath => format!(
            "hampath, corner-to-corner Hamiltonian paths ({})",
            if n_cells.is_multiple_of(2) {
                format!("OEIS A121788({n_cells})")
            } else {
                format!("0 by parity; A121788({n_cells}) counts longer non-Hamiltonian paths")
            }
        ),
        Problem::HamCycle => format!(
            "hamcycle, Hamiltonian cycles on {0}x{0} vertices ({1})",
            n_cells + 1,
            if n_cells.is_multiple_of(2) {
                "0 by parity".to_string()
            } else {
                format!("OEIS A003763({})", n_cells.div_ceil(2))
            }
        ),
    }
}

/// Did the run's audit sample cover anything at all?
///
/// An audit rate is a fraction of compute, but the unit is its resolution: a
/// `--ram-cap` that holds the whole array gives one unit a phase, and 1/64 of
/// that is nothing. A run that asked for coverage and got none is not attested,
/// it is unaudited — and *why* it got none matters to whoever has to fix it, so
/// the two reasons are told apart rather than both blamed on `--ram-cap`.
fn audit_coverage(sum: &Summary, rep: &mut Report) {
    if sum.audit_rate == 0.0 {
        rep.warn(
            "audit coverage",
            format!(
                "no audits requested (--audit-rate 0): no spot-check re-execution \
                 covered this run, and its {} units are unchecked by anything but \
                 the hash chain",
                sum.units
            ),
        );
        return;
    }
    if sum.audited_units > 0 {
        rep.pass(
            "audit coverage",
            format!(
                "{} of {} units recomputed and compared ({:.2}% at rate {})",
                sum.audited_units,
                sum.units,
                100.0 * sum.audited_units as f64 / sum.units.max(1) as f64,
                sum.audit_rate,
            ),
        );
        return;
    }
    // Zero samples at a positive rate. Sampling zero out of few units at a low
    // rate is ordinary; sampling zero because every phase was a single unit is
    // a configuration to fix.
    let expected = sum.audit_rate * sum.units as f64;
    let widest = sum.audit_records.iter().map(|r| r.units).max().unwrap_or(0);
    let cause = if sum.units == 0 {
        "the run committed no phase at all, so there was never a unit to sample"
    } else if widest <= 1 {
        "every phase was a single unit, so --ram-cap left the audit no resolution \
         finer than a whole phase"
    } else if expected < 1.0 {
        "at that expectation drawing none is ordinary sampling and not a symptom, \
         but the run is uncovered all the same: raise --audit-rate, or cut the \
         units smaller"
    } else {
        "the sample should not have been empty at that expectation"
    };
    rep.fail(
        "audit coverage",
        format!(
            "rate {} sampled 0 of {} units, an expectation of {expected:.2} — {cause}",
            sum.audit_rate, sum.units
        ),
    );
}

/// The per-phase `audited=` counts, redrawn rather than believed.
///
/// `CLAUDE.md` §6c's audit is only worth its cost if the count is a fact about
/// the run and not a number the run wrote about itself. The sampler is
/// `SplitMix64(BLAKE3(audit_seed ‖ phase))`, a documented function of fields the
/// manifest carries, so a verifier redraws it for every phase record — the ones
/// a resume superseded included — and compares.
fn audit_sample(sum: &Summary, rep: &mut Report) {
    let bad: Vec<String> = sum
        .audit_records
        .iter()
        .filter_map(|r| {
            let want = crate::m2disk::expected_audited_units(
                sum.audit_rate,
                sum.audit_seed,
                r.index,
                r.units,
            );
            (want != r.audited).then(|| {
                format!(
                    "phase {} claims {} of {} units, the seed draws {want}",
                    r.index, r.audited, r.units
                )
            })
        })
        .collect();
    rep.check(
        "audit sample",
        bad.is_empty(),
        if bad.is_empty() {
            format!(
                "every one of {} phase records matches the sample redrawn from \
                 (seed {}, phase, units)",
                sum.audit_records.len(),
                sum.audit_seed
            )
        } else {
            format!(
                "{} phase record(s) claim a sample the seed does not draw: {}",
                bad.len(),
                bad.join("; ")
            )
        },
    );
}

/// The residue file: consistent as a set, and bound to the manifest.
fn residue_checks(sum: &Summary, dir: &Path, residues: Option<&Path>, rep: &mut Report) {
    let rpath = residues
        .map(Path::to_path_buf)
        .unwrap_or_else(|| dir.join("residues.txt"));
    if !rpath.exists() {
        let skip = format!("skipped: no {}", rpath.display());
        rep.pass("residues (RNS)", skip.clone());
        rep.pass("residue binding", skip);
        return;
    }
    let set = std::fs::read_to_string(&rpath)
        .map_err(|e| e.to_string())
        .and_then(|t| rns::parse_residue_file(&t));
    let set = match set {
        Ok(s) => s,
        Err(e) => {
            rep.fail("residues (RNS)", format!("{}: {e}", rpath.display()));
            rep.fail("residue binding", "the residue file did not parse");
            return;
        }
    };

    // One pass carries one or two lanes, which is not a redundant set. That is
    // the normal state of a single run directory, not a fault: the check wants
    // every pass's `residues.txt` concatenated, via `--residues`.
    if set.residues.len() < 3 {
        rep.pass(
            "residues (RNS)",
            format!(
                "skipped: {} residue(s) in {} — a redundant check needs at least \
                 3, i.e. every pass of this N concatenated (--residues)",
                set.residues.len(),
                rpath.display()
            ),
        );
    } else {
        match set.check() {
            Ok(Verdict::Consistent { value }) => rep.pass(
                "residues (RNS)",
                format!(
                    "{} residues consistent; value has {} digits ({} bits) inside a \
                     {}-bit range",
                    set.residues.len(),
                    value.digits(),
                    value.bits(),
                    set.range().bits()
                ),
            ),
            Ok(Verdict::Located { index, prime, .. }) => rep.fail(
                "residues (RNS)",
                format!(
                    "residue {index} (prime {prime}) is faulty, if the set really is \
                     provisioned for this value; run rnscheck for the correction and \
                     the range margin"
                ),
            ),
            Ok(Verdict::Unattributable { reason, .. }) => rep.fail("residues (RNS)", reason),
            Err(e) => rep.fail("residues (RNS)", format!("{}: {e}", rpath.display())),
        }
    }

    if !sum.finished {
        rep.fail(
            "residue binding",
            format!(
                "{} exists, but the manifest has no final record committing to a \
                 residue: nothing binds the file to this run",
                rpath.display()
            ),
        );
        return;
    }
    match residue_binding(&sum.weight, sum.residue.as_deref(), &set) {
        Ok(detail) => rep.pass("residue binding", detail),
        Err(e) => rep.fail("residue binding", e),
    }
}

/// The lane primes a run's residue is taken under, read off its weight tag.
///
/// Empty for `mp61`, whose modulus is wider than the 32 bits the RNS tool's
/// Garner step keeps in a `u64` — a development mode, not a production lane.
pub fn lane_primes(weight: &str) -> Vec<u64> {
    let mut parts = weight.split(':');
    match parts.next() {
        Some("mp32" | "packed2") => parts.filter_map(|t| t.parse().ok()).collect(),
        _ => Vec::new(),
    }
}

/// Binds `residues.txt` to the manifest, in both directions.
///
/// The residue file is written by `m2run` *outside* the `mac` chain, so on its
/// own it is an unsigned note next to a signed record: edit it and every
/// manifest check still passes. This is what closes that gap. For each lane of
/// the run's weight tag, the file must carry an entry under that prime (the
/// manifest → file direction, which catches a deleted or renamed lane), and
/// every entry it does carry under one of those primes must be the value the
/// manifest's final record commits to (the file → manifest direction, which
/// catches an edited or duplicated one).
///
/// Entries under *other* primes are untouched: the normal input is every pass
/// of one `N` concatenated, and a pass can only speak for its own lanes.
pub fn residue_binding(
    weight: &str,
    residue: Option<&str>,
    set: &RnsSet,
) -> Result<String, String> {
    let primes = lane_primes(weight);
    if primes.is_empty() {
        return Ok(format!(
            "skipped: {weight} has no 31-bit lanes for a residue file to carry"
        ));
    }
    let field = residue.ok_or_else(|| {
        "the manifest's final record has no residue= field, so there is nothing to \
         bind the residue file to"
            .to_string()
    })?;
    if field == "none" {
        return Err("the manifest's final record recorded residue=none".to_string());
    }
    let lanes: Vec<&str> = field.split('|').collect();
    if lanes.len() != primes.len() {
        return Err(format!(
            "weight {weight} has {} lane(s) but residue={field} carries {}",
            primes.len(),
            lanes.len()
        ));
    }
    for (p, v) in primes.iter().zip(&lanes) {
        let v: u64 = v
            .parse()
            .map_err(|_| format!("residue={field} is not a decimal per lane"))?;
        let mut seen = 0usize;
        for r in set.residues.iter().filter(|r| r.prime == *p) {
            seen += 1;
            if r.value != v {
                return Err(format!(
                    "prime {p}: the manifest commits to {v}, the residue file says \
                     {}{}",
                    r.value,
                    if r.label.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", r.label)
                    }
                ));
            }
        }
        if seen == 0 {
            return Err(format!(
                "prime {p}: the manifest commits to residue {v} and the residue file \
                 has no entry under that prime"
            ));
        }
    }
    Ok(format!(
        "{} lane(s) of {weight}: the residue file agrees with the residue= the \
         manifest's final record commits to",
        primes.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{ManifestWriter, hex32};
    use std::path::PathBuf;

    /// A run directory that removes itself.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "m3check-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("scratch dir");
            Scratch(dir)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const N_CELLS: usize = 3;
    const SPLIT: usize = 2;
    const PRIME: u64 = 2_147_483_647;
    const RESIDUE: u64 = 123_456;
    const RATE: f64 = 0.5;
    const SEED: u64 = 7;

    /// The two family sizes a manifest for `(N_CELLS, SPLIT)` has to claim —
    /// recomputed here exactly as `verify` recomputes them, because a synthetic
    /// manifest that got them wrong would fail for the wrong reason.
    fn geometry() -> (u64, u64) {
        let tabs = ChunkTables::new(N_CELLS + 1, 1);
        (
            Layout::new(&tabs, SPLIT, None).total,
            Layout::new(&tabs, SPLIT, Some(SPLIT)).total,
        )
    }

    /// A complete, self-consistent manifest: real geometry, a closed-form
    /// ledger, and audit counts drawn from the seed the header records.
    fn write_manifest(dir: &Scratch, rate: f64, units: u64) -> PathBuf {
        let (slots, bp_slots) = geometry();
        let slot_bytes = 4u64;
        let path = dir.path("manifest.txt");
        let mut w = ManifestWriter::create(&path);
        w.append(
            "run",
            &[
                ("n_cells", N_CELLS.to_string()),
                ("n", (N_CELLS + 1).to_string()),
                ("split", SPLIT.to_string()),
                ("weight", format!("mp32:{PRIME}")),
                ("slot_bytes", slot_bytes.to_string()),
                ("slots", slots.to_string()),
                ("bp_slots", bp_slots.to_string()),
                ("epilogue", "deferred".into()),
                ("audit_rate", format!("{rate:?}")),
                ("audit_seed", SEED.to_string()),
                ("verify_reads", "true".into()),
                ("fault", "none".into()),
                ("code", "engine-rs-0.1.0+git=test".into()),
            ],
        );
        let phases = 2 * (N_CELLS + 1);
        let mut chain = [0u8; 32];
        let mut last_array = [0u8; 32];
        let mut written = 0u64;
        for i in 0..phases {
            let array = *blake3::Hasher::new()
                .update(format!("array{i}").as_bytes())
                .finalize()
                .as_bytes();
            let mut h = blake3::Hasher::new();
            h.update(&chain);
            h.update(&array);
            chain = *h.finalize().as_bytes();
            let bytes = if i.is_multiple_of(2) {
                bp_slots * slot_bytes
            } else {
                slots * slot_bytes
            };
            written += bytes;
            w.append(
                "phase",
                &[
                    ("index", i.to_string()),
                    ("kind", if i.is_multiple_of(2) { "A" } else { "B" }.into()),
                    ("row", (i / 2).to_string()),
                    ("array", hex32(&array)),
                    ("written", bytes.to_string()),
                    ("units", units.to_string()),
                    (
                        "audited",
                        crate::m2disk::expected_audited_units(rate, SEED, i, units).to_string(),
                    ),
                    ("chain", hex32(&chain)),
                ],
            );
            last_array = array;
        }
        w.append(
            "final",
            &[
                ("phases", phases.to_string()),
                ("run_chain", hex32(&chain)),
                ("final_array", hex32(&last_array)),
                ("bytes_written", written.to_string()),
                ("bytes_read", written.to_string()),
                ("unledgered", "0".into()),
                ("units", (units * phases as u64).to_string()),
                ("audited", "0".into()),
                ("arrays_kept", "false".into()),
                ("residue", RESIDUE.to_string()),
            ],
        );
        path
    }

    fn write_residues(dir: &Scratch, prime: u64, value: u64) -> PathBuf {
        let path = dir.path("residues.txt");
        std::fs::write(&path, format!("# a(4)\n{prime} {value} a4-test\n")).expect("residues");
        path
    }

    /// Rewrites the manifest with `edit` applied to its records, re-`mac`ing
    /// every line — the change a re-signer would make, which the `mac` chain
    /// cannot see and the semantic checks must.
    fn rechain(path: &Path, edit: impl FnOnce(&mut Vec<manifest::Record>)) {
        let text = std::fs::read_to_string(path).expect("manifest");
        let mut records = manifest::parse(&text).expect("parse");
        edit(&mut records);
        let mut w = ManifestWriter::create(path);
        for r in &records {
            let fields: Vec<(&str, String)> = r
                .fields
                .iter()
                .map(|(k, v)| (k.as_str(), v.clone()))
                .collect();
            w.append(&r.kind, &fields);
        }
    }

    fn set_field(r: &mut manifest::Record, key: &str, value: &str) {
        for f in &mut r.fields {
            if f.0 == key {
                f.1 = value.to_string();
                return;
            }
        }
        panic!("no {key}= in a {} record", r.kind);
    }

    fn run(dir: &Scratch) -> (Report, i32) {
        let mut rep = Report::new();
        let code = verify(&dir.0, None, true, &mut rep);
        (rep, code)
    }

    fn detail(rep: &Report, name: &str) -> String {
        rep.checks
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no {name} check in {:?}", rep.checks))
            .detail
            .clone()
    }

    fn ok(rep: &Report, name: &str) -> bool {
        rep.checks
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no {name} check"))
            .ok
    }

    #[test]
    fn a_well_formed_run_passes_every_check() {
        let dir = Scratch::new("ok");
        write_manifest(&dir, RATE, 8);
        write_residues(&dir, PRIME, RESIDUE);
        let (rep, code) = run(&dir);
        assert_eq!(rep.failed(), 0, "{:?}", rep.checks);
        assert_eq!(code, 0);
        assert_eq!(rep.warned(), 0);
        assert!(rep.verdict().starts_with("VERDICT: the run's record"));
        // The whole surface is there, so a later check that silently stopped
        // being emitted would be caught.
        let names: Vec<&str> = rep.checks.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "manifest mac chain",
                "run hash chain",
                "run finished",
                "no fault injected",
                "read-back digests",
                "audit coverage",
                "audit sample",
                "array geometry",
                "ledger total",
                "ledger per phase",
                "final array digest",
                "residues (RNS)",
                "residue binding",
            ]
        );
    }

    #[test]
    fn an_edited_manifest_byte_fails_the_mac_chain() {
        let dir = Scratch::new("mac");
        let path = write_manifest(&dir, RATE, 8);
        let text = std::fs::read_to_string(&path).expect("manifest");
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        let (body, mac) = lines[3].rsplit_once(" mac=").expect("mac");
        lines[3] = format!("{}0 mac={mac}", &body[..body.len() - 1]);
        std::fs::write(&path, lines.join("\n") + "\n").expect("write");
        let (rep, code) = run(&dir);
        assert_eq!(code, 1);
        assert!(!ok(&rep, "manifest mac chain"));
        assert!(detail(&rep, "manifest mac chain").contains("chain broken"));
        assert!(rep.verdict().contains("FAILED"));
    }

    #[test]
    fn a_rechained_manifest_fails_the_run_chain() {
        let dir = Scratch::new("rechain");
        let path = write_manifest(&dir, RATE, 8);
        rechain(&path, |recs| {
            set_field(&mut recs[3], "array", &hex32(&[0xab; 32]))
        });
        let (rep, code) = run(&dir);
        assert_eq!(code, 1);
        assert!(ok(&rep, "manifest mac chain"), "the re-mac should verify");
        assert!(!ok(&rep, "run hash chain"));
        assert!(detail(&rep, "run hash chain").contains("chains to"));
    }

    /// A1: the per-phase `audited=` count is self-reported, so the verifier
    /// redraws it. Inflating one — the cheapest way to make an unaudited run
    /// look covered — must fail.
    #[test]
    fn an_inflated_audit_count_is_caught() {
        let dir = Scratch::new("audit-inflated");
        let path = write_manifest(&dir, RATE, 8);
        write_residues(&dir, PRIME, RESIDUE);
        let honest = manifest::verify(
            &manifest::parse(&std::fs::read_to_string(&path).expect("manifest")).expect("parse"),
        )
        .expect("semantics")
        .audit_records[2];
        rechain(&path, |recs| {
            set_field(&mut recs[3], "audited", &(honest.audited + 1).to_string());
        });
        let (rep, code) = run(&dir);
        assert_eq!(code, 1);
        assert!(!ok(&rep, "audit sample"));
        let d = detail(&rep, "audit sample");
        assert!(d.contains("phase 2 claims"), "{d}");
        assert!(d.contains("the seed draws"), "{d}");
    }

    /// The same, in the other direction: a phase that claims *fewer* audits
    /// than the seed draws did not run the sample it says it ran.
    #[test]
    fn a_deflated_audit_count_is_caught() {
        let dir = Scratch::new("audit-deflated");
        let path = write_manifest(&dir, 1.0, 8);
        rechain(&path, |recs| set_field(&mut recs[1], "audited", "7"));
        let (rep, _) = run(&dir);
        assert!(!ok(&rep, "audit sample"));
        assert!(detail(&rep, "audit sample").contains("phase 0 claims 7 of 8"));
    }

    /// The recomputation is not vacuous: at a rate strictly between 0 and 1 it
    /// is a real draw, different from phase to phase and neither empty nor
    /// everything.
    #[test]
    fn the_redrawn_sample_is_a_real_sample() {
        let counts: Vec<u64> = (0..8)
            .map(|ph| crate::m2disk::expected_audited_units(0.25, SEED, ph, 64))
            .collect();
        assert!(counts.iter().all(|&c| c > 0 && c < 64), "{counts:?}");
        assert!(
            counts.iter().any(|&c| c != counts[0]),
            "every phase drew the same count: {counts:?}"
        );
        assert_eq!(
            crate::m2disk::expected_audited_units(0.0, SEED, 0, 64),
            0,
            "rate 0 must take no draw at all"
        );
        assert_eq!(crate::m2disk::expected_audited_units(1.0, SEED, 0, 64), 64);
    }

    /// A3: a run that asked for no audits is consistent, not covered, and the
    /// verdict has to say so — while still exiting 0, as the policy already
    /// allowed.
    #[test]
    fn an_unaudited_run_passes_with_a_visible_warning() {
        let dir = Scratch::new("audit-zero");
        write_manifest(&dir, 0.0, 8);
        let (rep, code) = run(&dir);
        assert_eq!(code, 0);
        assert_eq!(rep.failed(), 0);
        assert_eq!(rep.warned(), 1);
        assert!(ok(&rep, "audit coverage"));
        let v = rep.verdict();
        assert!(v.contains("NOT FULLY COVERED"), "{v}");
        assert!(v.contains("audit coverage"), "{v}");
        assert_eq!(
            Report::marker(rep.checks.iter().find(|c| c.warn).expect("a warning")),
            "??"
        );
    }

    /// A2: zero samples at a positive rate fails either way, but the message
    /// must not blame `--ram-cap` when the expectation was ~0 to begin with.
    #[test]
    fn zero_samples_is_diagnosed_by_cause() {
        // Coarse: one unit a phase, so the cap left no resolution.
        let coarse = Scratch::new("audit-coarse");
        write_manifest(&coarse, 0.015625, 1);
        let (rep, code) = run(&coarse);
        assert_eq!(code, 1);
        let d = detail(&rep, "audit coverage");
        assert!(d.contains("--ram-cap"), "{d}");

        // Fine-grained but a low rate over few units: 8 phases x 3 units at
        // 1/64 expects 0.375 samples, and drawing none is ordinary.
        let thin = Scratch::new("audit-thin");
        let path = write_manifest(&thin, 0.015625, 3);
        let sum = manifest::verify(
            &manifest::parse(&std::fs::read_to_string(&path).expect("manifest")).expect("parse"),
        )
        .expect("semantics");
        assert_eq!(sum.audited_units, 0, "this size must draw nothing");
        let (rep, code) = run(&thin);
        assert_eq!(code, 1);
        let d = detail(&rep, "audit coverage");
        assert!(d.contains("ordinary sampling"), "{d}");
        assert!(!d.contains("--ram-cap"), "{d}");
    }

    #[test]
    fn a_wrong_geometry_and_a_wrong_ledger_are_caught() {
        let dir = Scratch::new("geometry");
        let path = write_manifest(&dir, RATE, 8);
        let (slots, _) = geometry();
        rechain(&path, |recs| {
            set_field(&mut recs[0], "slots", &(slots + 1).to_string())
        });
        let (rep, code) = run(&dir);
        assert_eq!(code, 1);
        assert!(!ok(&rep, "array geometry"));
        // The ledger's closed form is in the same fields, so it moves too.
        assert!(!ok(&rep, "ledger total"));

        let per = Scratch::new("ledger-phase");
        let path = write_manifest(&per, RATE, 8);
        rechain(&path, |recs| {
            // The footer restates the total, and `manifest::verify` insists the
            // two agree, so a plausible edit has to move both.
            let w: u64 = recs[2].get("written").expect("written").parse().unwrap();
            set_field(&mut recs[2], "written", &(w + 8).to_string());
            let last = recs.len() - 1;
            let t: u64 = recs[last]
                .get("bytes_written")
                .expect("bytes_written")
                .parse()
                .unwrap();
            set_field(&mut recs[last], "bytes_written", &(t + 8).to_string());
        });
        let (rep, code) = run(&per);
        assert_eq!(code, 1);
        assert!(!ok(&rep, "ledger per phase"));
        assert!(detail(&rep, "ledger per phase").contains("[1]"));
    }

    /// M1: `residues.txt` is written outside the `mac` chain, so the verifier
    /// has to bind it to the residue the manifest committed to.
    #[test]
    fn a_residue_file_that_disagrees_with_the_manifest_is_caught() {
        let dir = Scratch::new("residue-edited");
        write_manifest(&dir, RATE, 8);
        write_residues(&dir, PRIME, RESIDUE + 1);
        let (rep, code) = run(&dir);
        assert_eq!(code, 1);
        assert!(!ok(&rep, "residue binding"));
        let d = detail(&rep, "residue binding");
        assert!(d.contains("commits to 123456"), "{d}");
        assert!(d.contains("123457"), "{d}");
    }

    #[test]
    fn a_residue_file_missing_this_run_s_lane_is_caught() {
        let dir = Scratch::new("residue-absent");
        write_manifest(&dir, RATE, 8);
        // A file full of other passes' lanes says nothing about this run.
        write_residues(&dir, 2_147_483_629, RESIDUE);
        let (rep, code) = run(&dir);
        assert_eq!(code, 1);
        let d = detail(&rep, "residue binding");
        assert!(d.contains("no entry under that prime"), "{d}");
    }

    /// The binding is a pure function of three inputs, so its corners are
    /// worth pinning down without a run directory around them.
    #[test]
    fn the_binding_checks_both_directions() {
        let file = |pairs: &[(u64, u64)]| {
            RnsSet::new(
                pairs
                    .iter()
                    .map(|&(prime, value)| rns::Residue {
                        prime,
                        value,
                        label: "pass0".into(),
                    })
                    .collect(),
            )
        };
        let two = file(&[
            (2_147_483_647, 11),
            (2_147_483_629, 22),
            (2_147_483_587, 33),
        ]);

        // Both lanes of a packed2 pass present and equal.
        let tag = "packed2:2147483647:2147483629";
        assert!(residue_binding(tag, Some("11|22"), &two).is_ok());
        // Lanes are positional: swapping them is a mismatch, not a match.
        assert!(residue_binding(tag, Some("22|11"), &two).is_err());
        // A lane the file does not carry.
        assert!(
            residue_binding("packed2:2147483647:999983", Some("11|1"), &two)
                .unwrap_err()
                .contains("no entry under that prime")
        );
        // A residue field that does not match the tag's lane count.
        assert!(
            residue_binding(tag, Some("11"), &two)
                .unwrap_err()
                .contains("carries 1")
        );
        // A run that never committed a residue.
        assert!(
            residue_binding(tag, None, &two)
                .unwrap_err()
                .contains("no residue=")
        );
        assert!(residue_binding(tag, Some("none"), &two).is_err());
        // A duplicated entry that disagrees with itself is caught from the
        // file → manifest direction.
        let dup = file(&[(2_147_483_647, 11), (2_147_483_647, 12)]);
        assert!(residue_binding("mp32:2147483647", Some("11"), &dup).is_err());
        // mp61 has no 31-bit lanes to bind, and says so rather than failing.
        assert!(
            residue_binding("mp61", None, &two)
                .expect("mp61 is skipped")
                .contains("skipped")
        );
        assert_eq!(lane_primes("mp32:2147483647"), vec![2_147_483_647]);
        assert_eq!(lane_primes(tag), vec![2_147_483_647, 2_147_483_629]);
        assert!(lane_primes("mp61").is_empty());
    }

    /// A residue file next to a run that never finished is unbindable: there is
    /// no committed residue for it to agree with.
    #[test]
    fn residues_beside_an_unfinished_run_do_not_bind() {
        let dir = Scratch::new("residue-unfinished");
        let path = write_manifest(&dir, RATE, 8);
        write_residues(&dir, PRIME, RESIDUE);
        let text = std::fs::read_to_string(&path).expect("manifest");
        let lines: Vec<&str> = text.lines().collect();
        std::fs::write(&path, lines[..lines.len() - 1].join("\n") + "\n").expect("write");
        let (rep, code) = run(&dir);
        assert_eq!(code, 1);
        assert!(!ok(&rep, "run finished"));
        assert!(!ok(&rep, "residue binding"));
        assert!(detail(&rep, "residue binding").contains("no final record"));
    }

    #[test]
    fn a_fault_injected_or_unverified_run_does_not_attest() {
        let inject = Scratch::new("injected");
        let path = write_manifest(&inject, RATE, 8);
        rechain(&path, |recs| {
            set_field(&mut recs[0], "fault", "WrittenBit{phase:3}")
        });
        let (rep, code) = run(&inject);
        assert_eq!(code, 1);
        assert!(!ok(&rep, "no fault injected"));

        let noread = Scratch::new("no-readback");
        let path = write_manifest(&noread, RATE, 8);
        rechain(&path, |recs| {
            set_field(&mut recs[0], "verify_reads", "false")
        });
        let (rep, code) = run(&noread);
        assert_eq!(code, 1);
        assert!(!ok(&rep, "read-back digests"));
    }

    #[test]
    fn a_missing_manifest_is_a_failure_not_a_pass() {
        let dir = Scratch::new("missing");
        let (rep, code) = run(&dir);
        assert_eq!(code, 1);
        assert!(!ok(&rep, "manifest present"));
    }
}
