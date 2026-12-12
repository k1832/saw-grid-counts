//! Milestone M3, component 1: the run manifest.
//!
//! `src/m2disk.rs` already chains a BLAKE3 digest per phase into a run hash, and
//! writes a checkpoint that names the *current* array. That is enough to resume
//! a run and enough to compare two runs, but it is not enough to *audit* one:
//! the checkpoint is overwritten every phase, so nothing on disk says what the
//! run looked like on the way through, and nothing says what parameters produced
//! it.
//!
//! The manifest is that record. It is a small text file — one line per phase,
//! plus a header and a footer — that is
//!
//! - **append-only and fsync'd**, so a crash truncates it at a line boundary
//!   rather than losing it, and a resume continues it;
//! - **self-describing**: the header carries `N`, the split column, the
//!   arithmetic, the layer-plan epilogue, both family sizes, the audit
//!   parameters and the code version, so a verifier needs the manifest and
//!   nothing else to know what it is checking;
//! - **self-authenticating against accidental damage**: every line ends with a
//!   `mac=` that chains BLAKE3 over the previous line's `mac` and this line's
//!   text, so a single altered byte anywhere breaks every line after it.
//!
//! # What the chain does and does not mean
//!
//! `CLAUDE.md` §6c's DEFAULT threat model is **random hardware faults**, not a
//! malicious prover. The chain is a keyless hash chain: anyone who edits the
//! file can recompute it. It detects bit rot, truncation, a half-written line
//! and a mixed-up pair of runs. It is not a signature and proves nothing about
//! intent — never call it a certificate.
//!
//! # What the chain covers
//!
//! Array digests, byte counts and run parameters only. Transition counts, live
//! state counts and timings are deliberately absent: `MEMORY.md` records that
//! both transition counts and peak live counts are **prime-dependent** (a state
//! whose weight is `0` mod this pass's prime is skipped), so binding them would
//! make two arithmetically equivalent runs disagree. Timings are
//! nondeterministic for the obvious reason.

use crate::engine2::Problem;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

pub const MAGIC: &str = "engine-rs-manifest-v1";

pub fn hex32(h: &[u8; 32]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// `engine-rs 0.1.0`, plus the checked-out commit when one can be read, plus a
/// marker when that commit is not what the tree actually held.
///
/// The commit is read straight out of `.git` rather than shelled out to `git`:
/// a manifest writer must not depend on a program being installed. The search
/// starts at the *source* tree the binary was built from, not the run directory
/// — a run directory is usually a scratch mount with no repository under it —
/// so a binary copied to another machine records `git=none` rather than
/// something misleading.
///
/// A bare commit hash is a claim that the source is that commit, and a working
/// tree with uncommitted edits in it is not. `git status --porcelain` on the
/// source tree decides, and its answer becomes a suffix on the hash:
///
/// - `git=<sha>` — the tree matched the commit;
/// - `git=<sha>+dirty` — it did not, so the commit does not identify what ran;
/// - `git=<sha>+dirty-unknown` — the question could not be answered (no `git`
///   on this machine, or the command failed), so neither claim is made.
///
/// This is the one place the manifest shells out, it is read-only, it happens
/// once per run, and a failure degrades to `dirty-unknown` rather than
/// aborting. The commit itself is still read without it. `--porcelain` counts
/// untracked files as well as modified ones, so a stray file in the source tree
/// marks the run dirty — the conservative direction for a field whose job is to
/// stop a hash standing in for source nobody has.
///
/// The remaining limit worth knowing before quoting this field in a paper: it
/// is read at **run** time, so a binary run from a source tree that has moved
/// on since the build records the tree's state, not the build's. It identifies
/// a build, it does not pin one.
pub fn code_version() -> String {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"));
    let here = Path::new(".");
    let (head, dir) = git_head(src)
        .map(|h| (h, src))
        .or_else(|| git_head(here).map(|h| (h, here)))
        .unwrap_or_else(|| ("none".to_string(), src));
    let mark = if head == "none" {
        ""
    } else {
        dirty_marker(worktree_dirty(dir))
    };
    format!("engine-rs-{} git={head}{mark}", env!("CARGO_PKG_VERSION"))
}

/// The suffix a `git status --porcelain` answer earns.
///
/// Split out from the process spawn so the mapping is testable without a
/// repository in a particular state.
fn dirty_marker(dirty: Option<bool>) -> &'static str {
    match dirty {
        Some(true) => "+dirty",
        Some(false) => "",
        None => "+dirty-unknown",
    }
}

/// Whether the working tree at `dir` differs from `HEAD`; `None` when `git`
/// could not answer.
fn worktree_dirty(dir: &Path) -> Option<bool> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["status", "--porcelain"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| !out.stdout.iter().all(u8::is_ascii_whitespace))
}

fn git_head(start: &Path) -> Option<String> {
    let mut dir = start.canonicalize().ok()?;
    loop {
        if let Some(g) = git_dir(&dir.join(".git")) {
            return head_of(&g);
        }
        dir = dir.parent()?.to_path_buf();
    }
}

/// The real git directory behind a `.git` entry, which is a *file* holding
/// `gitdir: <path>` in a worktree or a submodule checkout.
fn git_dir(entry: &Path) -> Option<PathBuf> {
    if entry.is_dir() {
        return Some(entry.to_path_buf());
    }
    let body = std::fs::read_to_string(entry).ok()?;
    let target = Path::new(body.strip_prefix("gitdir:")?.trim());
    Some(if target.is_absolute() {
        target.to_path_buf()
    } else {
        entry.parent()?.join(target)
    })
}

fn head_of(git: &Path) -> Option<String> {
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    let Some(r) = head.strip_prefix("ref: ") else {
        return Some(head.to_string());
    };
    if let Ok(h) = std::fs::read_to_string(git.join(r)) {
        return Some(h.trim().to_string());
    }
    // A packed ref: the loose file was never written.
    let packed = std::fs::read_to_string(git.join("packed-refs")).ok()?;
    packed.lines().find_map(|line| {
        line.split_once(' ')
            .filter(|(_, name)| name.trim() == r)
            .map(|(h, _)| h.to_string())
    })
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// Appends `mac`-chained lines to a manifest file.
pub struct ManifestWriter {
    path: PathBuf,
    mac: [u8; 32],
}

fn chain(prev: &[u8; 32], line: &str) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(prev);
    h.update(line.as_bytes());
    *h.finalize().as_bytes()
}

impl ManifestWriter {
    /// Starts a fresh manifest.
    ///
    /// A manifest already at that path is **renamed aside**, not overwritten:
    /// the array files a run leaves behind can be recreated, and its record
    /// cannot. Starting a second run in a directory that already holds one is
    /// a normal thing to do by accident, and losing the first run's commitment
    /// to it would be the one failure this whole stage exists to prevent.
    pub fn create(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        if path.exists() {
            let mut n = 0u32;
            let aside = loop {
                let c = path.with_extension(format!("superseded.{n}"));
                if !c.exists() {
                    break c;
                }
                n += 1;
            };
            std::fs::rename(&path, &aside).expect("set the old manifest aside");
        }
        let mut f = File::create(&path).expect("create manifest");
        writeln!(f, "{MAGIC}").expect("manifest write");
        f.sync_all().expect("manifest sync");
        let w = ManifestWriter {
            path,
            mac: *blake3::Hasher::new()
                .update(MAGIC.as_bytes())
                .finalize()
                .as_bytes(),
        };
        w.sync_dir();
        w
    }

    /// Re-opens a manifest for appending, picking the chain up from its last
    /// line. Fails loudly if that file is not a manifest or its chain is
    /// already broken — a resume must not extend a damaged record.
    pub fn append_to(path: impl Into<PathBuf>) -> Result<Self, String> {
        let path = path.into();
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let records = parse(&text)?;
        let mac = records.last().map_or(
            *blake3::Hasher::new()
                .update(MAGIC.as_bytes())
                .finalize()
                .as_bytes(),
            |r| r.mac,
        );
        Ok(ManifestWriter { path, mac })
    }

    fn sync_dir(&self) {
        if let Some(dir) = self.path.parent()
            && let Ok(d) = File::open(dir)
        {
            let _ = d.sync_all();
        }
    }

    /// Appends one record and fsyncs it.
    pub fn append(&mut self, kind: &str, fields: &[(&str, String)]) {
        let mut line = String::from(kind);
        for (k, v) in fields {
            assert!(
                !v.contains(' ') && !v.contains('\n'),
                "manifest field {k} must be a single token, got {v:?}"
            );
            write!(line, " {k}={v}").expect("string write");
        }
        self.mac = chain(&self.mac, &line);
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .expect("open manifest");
        writeln!(f, "{line} mac={}", hex32(&self.mac)).expect("manifest write");
        f.sync_all().expect("manifest sync");
    }

    /// The last line's `mac`: the manifest's commitment to itself so far.
    pub fn mac(&self) -> [u8; 32] {
        self.mac
    }
}

// ---------------------------------------------------------------------------
// Reading and verifying
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Record {
    pub kind: String,
    pub fields: Vec<(String, String)>,
    pub mac: [u8; 32],
}

impl Record {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn need(&self, key: &str) -> Result<&str, String> {
        self.get(key)
            .ok_or_else(|| format!("{} record has no {key}=", self.kind))
    }

    pub fn num(&self, key: &str) -> Result<u64, String> {
        self.need(key)?
            .parse()
            .map_err(|_| format!("{} record: {key} is not a number", self.kind))
    }

    pub fn digest(&self, key: &str) -> Result<[u8; 32], String> {
        unhex32(self.need(key)?)
            .ok_or_else(|| format!("{} record: {key} is not a digest", self.kind))
    }
}

/// Parses a manifest and checks every line's `mac` against the chain.
///
/// This is the tamper check: any edited byte in any line changes that line's
/// `mac` and every one after it.
pub fn parse(text: &str) -> Result<Vec<Record>, String> {
    let mut lines = text.lines();
    match lines.next() {
        Some(MAGIC) => {}
        Some(other) => return Err(format!("not a manifest: first line is {other:?}")),
        None => return Err("manifest is empty".to_string()),
    }
    let mut mac = *blake3::Hasher::new()
        .update(MAGIC.as_bytes())
        .finalize()
        .as_bytes();
    let mut out = Vec::new();
    for (i, line) in lines.enumerate() {
        let ln = i + 2;
        if line.trim().is_empty() {
            return Err(format!("line {ln} is blank; a manifest has no blank lines"));
        }
        let (body, got) = line
            .rsplit_once(" mac=")
            .ok_or_else(|| format!("line {ln} has no mac="))?;
        let got = unhex32(got).ok_or_else(|| format!("line {ln}: mac is not a digest"))?;
        mac = chain(&mac, body);
        if got != mac {
            return Err(format!(
                "manifest chain broken at line {ln}: recorded mac {} but the \
                 text hashes to {}",
                hex32(&got),
                hex32(&mac)
            ));
        }
        let mut toks = body.split(' ');
        let kind = toks.next().unwrap_or("").to_string();
        let mut fields = Vec::new();
        for t in toks {
            let (k, v) = t
                .split_once('=')
                .ok_or_else(|| format!("line {ln}: {t:?} is not key=value"))?;
            fields.push((k.to_string(), v.to_string()));
        }
        out.push(Record { kind, fields, mac });
    }
    Ok(out)
}

/// What a manifest says about a finished (or in-progress) run.
#[derive(Clone, Debug)]
pub struct Summary {
    pub n_cells: usize,
    /// What the run counted. Manifests written before the problem variants
    /// existed carry no `problem=` line and are read as [`Problem::Saw`], which
    /// is the only thing the engine could have been doing then.
    pub problem: Problem,
    pub split: usize,
    pub weight: String,
    pub slot_bytes: usize,
    pub slots: u64,
    pub bp_slots: u64,
    pub audit_rate: f64,
    pub audit_seed: u64,
    pub code: String,
    /// Phase digests along the run's effective path, indexed by phase.
    pub phase_digests: Vec<[u8; 32]>,
    /// Bytes each phase wrote, along the effective path.
    pub phase_written: Vec<u64>,
    /// Every `phase` record's `(index, units, audited)`, in file order and
    /// including any a later resume superseded.
    ///
    /// Not truncated the way `phase_digests` is: each record is an independent
    /// claim about a sample a verifier can redraw from `(audit_seed, index,
    /// units)`, so a superseded phase's count is checkable too, and a run that
    /// inflated one would otherwise hide it behind a rewind.
    pub audit_records: Vec<AuditRecord>,
    pub run_chain: [u8; 32],
    pub bytes_written: u64,
    pub resumes: usize,
    /// Every distinct `code=` seen: the header's, then any a `resume` record
    /// added. More than one means the binary changed mid-run.
    pub code_versions: Vec<String>,
    pub audited_units: u64,
    pub units: u64,
    pub finished: bool,
    /// Whether the run re-derived each phase's input digest as it read it.
    pub verify_reads: bool,
    /// The header's `fault=` field: `"none"` for a real run.
    pub fault: String,
    /// The `residue=` the final record commits to: one decimal per lane,
    /// `|`-separated, exactly as the weight type prints it. `None` until the
    /// run finishes.
    pub residue: Option<String>,
    /// `mac` of the last line: the manifest's own commitment.
    pub manifest_mac: [u8; 32],
}

/// One `phase` record's claim about its spot-check sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditRecord {
    pub index: usize,
    pub units: u64,
    pub audited: u64,
}

/// Replays a manifest's records into a [`Summary`], checking as it goes that
/// the run-hash chain is exactly what the phase digests imply, that phase
/// indices march in order, and that every `resume` rewinds to a state the file
/// itself recorded.
pub fn verify(records: &[Record]) -> Result<Summary, String> {
    let head = records
        .first()
        .filter(|r| r.kind == "run")
        .ok_or("manifest does not start with a run record")?;

    let problem = match head.get("problem") {
        None => Problem::Saw,
        Some(tag) => {
            Problem::parse(tag).ok_or_else(|| format!("run record: unknown problem {tag:?}"))?
        }
    };
    let mut sum = Summary {
        n_cells: head.num("n_cells")? as usize,
        problem,
        split: head.num("split")? as usize,
        weight: head.need("weight")?.to_string(),
        slot_bytes: head.num("slot_bytes")? as usize,
        slots: head.num("slots")?,
        bp_slots: head.num("bp_slots")?,
        audit_rate: head
            .need("audit_rate")?
            .parse()
            .map_err(|_| "audit_rate is not a number".to_string())?,
        audit_seed: head.num("audit_seed")?,
        code: head.need("code")?.to_string(),
        code_versions: vec![head.need("code")?.to_string()],
        phase_digests: Vec::new(),
        phase_written: Vec::new(),
        audit_records: Vec::new(),
        run_chain: [0u8; 32],
        bytes_written: 0,
        resumes: 0,
        audited_units: 0,
        units: 0,
        finished: false,
        // Older manifests predate these fields; absent means "the M2 default",
        // which for reads is on and for fault injection is off.
        verify_reads: head.get("verify_reads") != Some("false"),
        fault: head.get("fault").unwrap_or("none").to_string(),
        residue: None,
        manifest_mac: records.last().map_or([0u8; 32], |r| r.mac),
    };

    // Every phase digest ever recorded, by index, so a `resume` can be checked
    // against the state the manifest itself says the run was in.
    let mut history: Vec<([u8; 32], [u8; 32], u64)> = Vec::new(); // (array, chain, cum written)
    let mut next = 0usize;

    for (i, r) in records.iter().enumerate().skip(1) {
        match r.kind.as_str() {
            "phase" => {
                let idx = r.num("index")? as usize;
                if idx != next {
                    return Err(format!(
                        "record {}: phase index {idx} out of order (expected {next})",
                        i + 1
                    ));
                }
                let array = r.digest("array")?;
                let want = {
                    let mut h = blake3::Hasher::new();
                    h.update(&sum.run_chain);
                    h.update(&array);
                    *h.finalize().as_bytes()
                };
                let got = r.digest("chain")?;
                if got != want {
                    return Err(format!(
                        "record {}: phase {idx} chain is {} but its array digest \
                         chains to {}",
                        i + 1,
                        hex32(&got),
                        hex32(&want)
                    ));
                }
                sum.run_chain = got;
                sum.bytes_written += r.num("written")?;
                let audited = r.num("audited")?;
                let units = r.num("units")?;
                sum.audited_units += audited;
                sum.units += units;
                sum.audit_records.push(AuditRecord {
                    index: idx,
                    units,
                    audited,
                });
                if history.len() <= idx {
                    history.resize(idx + 1, ([0u8; 32], [0u8; 32], 0));
                }
                history[idx] = (array, got, sum.bytes_written);
                sum.phase_digests.truncate(idx);
                sum.phase_written.truncate(idx);
                sum.phase_digests.push(array);
                sum.phase_written.push(r.num("written")?);
                next = idx + 1;
            }
            "resume" => {
                let done = r.num("phases_done")? as usize;
                let chain = r.digest("chain")?;
                let written = r.num("bytes_written")?;
                if done > next {
                    return Err(format!(
                        "record {}: resume claims {done} phases done but the \
                         manifest records only {next}",
                        i + 1
                    ));
                }
                let (want_chain, want_written) = if done == 0 {
                    ([0u8; 32], 0)
                } else {
                    let h = history
                        .get(done - 1)
                        .ok_or_else(|| format!("record {}: no phase {}", i + 1, done - 1))?;
                    (h.1, h.2)
                };
                if chain != want_chain {
                    return Err(format!(
                        "record {}: resume chain {} does not match the state after \
                         phase {} ({})",
                        i + 1,
                        hex32(&chain),
                        done as i64 - 1,
                        hex32(&want_chain)
                    ));
                }
                if written != want_written {
                    return Err(format!(
                        "record {}: resume bytes_written {written} does not match \
                         the {want_written} the manifest accumulates",
                        i + 1
                    ));
                }
                sum.run_chain = chain;
                sum.bytes_written = written;
                sum.resumes += 1;
                if let Some(c) = r
                    .get("code")
                    .filter(|c| !sum.code_versions.iter().any(|x| x == c))
                {
                    sum.code_versions.push(c.to_string());
                }
                // A crash between a phase's manifest line and its checkpoint
                // leaves the manifest one phase ahead; the resume rewinds onto
                // it and the phase is redone, so drop what the rewind
                // supersedes.
                sum.phase_digests.truncate(done);
                sum.phase_written.truncate(done);
                next = done;
            }
            "final" => {
                let phases = r.num("phases")? as usize;
                if phases != next {
                    return Err(format!(
                        "final record claims {phases} phases; the manifest records {next}"
                    ));
                }
                let chain = r.digest("run_chain")?;
                if chain != sum.run_chain {
                    return Err(format!(
                        "final run_chain {} does not match the chain the phases \
                         build ({})",
                        hex32(&chain),
                        hex32(&sum.run_chain)
                    ));
                }
                let written = r.num("bytes_written")?;
                if written != sum.bytes_written {
                    return Err(format!(
                        "final bytes_written {written} does not match the {} the \
                         phase records add up to",
                        sum.bytes_written
                    ));
                }
                // Restated on the footer for a reader's convenience, so it has
                // to be checked or it is a second, unchecked, authority on the
                // same fact.
                if let Some(last) = sum.phase_digests.last()
                    && let Ok(final_array) = r.digest("final_array")
                    && final_array != *last
                {
                    return Err(format!(
                        "final final_array {} is not the last phase's digest ({})",
                        hex32(&final_array),
                        hex32(last)
                    ));
                }
                sum.residue = r.get("residue").map(str::to_string);
                sum.finished = true;
            }
            other => return Err(format!("record {}: unknown kind {other:?}", i + 1)),
        }
    }
    Ok(sum)
}

/// Bytes a complete run must write, from the geometry alone.
///
/// A row is one phase A and one phase B; A writes the `bp = Some(j)` family and
/// B the `bp = None` one, so `n` rows write `n * (slots + bp_slots)` slots — a
/// closed form in `(N, split, slot width)`, independent of the prime, the unit
/// shape and the thread count. [`Summary::expected_bytes_written`] checks a
/// finished run against it; `m2run --plan` quotes it before one starts.
pub fn expected_bytes_written(n_cells: usize, slots: u64, bp_slots: u64, slot_bytes: usize) -> u64 {
    (n_cells as u64 + 1) * (slots + bp_slots) * slot_bytes as u64
}

impl Summary {
    /// This run's [`expected_bytes_written`].
    pub fn expected_bytes_written(&self) -> u64 {
        expected_bytes_written(self.n_cells, self.slots, self.bp_slots, self.slot_bytes)
    }

    /// Bytes phase `index` must have written: the family it lands in.
    pub fn expected_phase_bytes(&self, index: usize) -> u64 {
        let slots = if index.is_multiple_of(2) {
            self.bp_slots
        } else {
            self.slots
        };
        slots * self.slot_bytes as u64
    }

    pub fn total_phases(&self) -> usize {
        2 * (self.n_cells + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "manifest-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&p);
        p
    }

    fn tiny_run(path: &Path, phases: usize) -> Vec<[u8; 32]> {
        let mut w = ManifestWriter::create(path);
        w.append(
            "run",
            &[
                ("n_cells", "3".into()),
                ("n", "4".into()),
                ("split", "2".into()),
                ("weight", "mp61".into()),
                ("slot_bytes", "8".into()),
                ("slots", "100".into()),
                ("bp_slots", "140".into()),
                ("epilogue", "deferred".into()),
                ("audit_rate", "0.015625".into()),
                ("audit_seed", "7".into()),
                ("code", "test".into()),
            ],
        );
        let mut chain = [0u8; 32];
        let mut digests = Vec::new();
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
            let bytes = if i.is_multiple_of(2) { 1120 } else { 800 };
            written += bytes;
            w.append(
                "phase",
                &[
                    ("index", i.to_string()),
                    ("kind", if i.is_multiple_of(2) { "A" } else { "B" }.into()),
                    ("row", (i / 2).to_string()),
                    ("array", hex32(&array)),
                    ("written", bytes.to_string()),
                    ("units", "4".into()),
                    ("audited", "1".into()),
                    ("chain", hex32(&chain)),
                ],
            );
            digests.push(array);
        }
        w.append(
            "final",
            &[
                ("phases", phases.to_string()),
                ("run_chain", hex32(&chain)),
                ("bytes_written", written.to_string()),
                ("bytes_read", written.to_string()),
                ("unledgered", "0".into()),
                ("residue", "1234|5678".into()),
            ],
        );
        digests
    }

    #[test]
    fn a_well_formed_manifest_verifies() {
        let p = scratch("ok");
        let digests = tiny_run(&p, 8);
        let text = std::fs::read_to_string(&p).unwrap();
        let sum = verify(&parse(&text).unwrap()).unwrap();
        assert_eq!(sum.n_cells, 3);
        assert_eq!(sum.split, 2);
        assert_eq!(sum.phase_digests, digests);
        assert!(sum.finished);
        assert_eq!(sum.total_phases(), 8);
        assert_eq!(sum.bytes_written, 4 * 1120 + 4 * 800);
        assert_eq!(sum.expected_bytes_written(), 4 * (100 + 140) * 8);
        assert_eq!(sum.expected_phase_bytes(0), 140 * 8);
        assert_eq!(sum.expected_phase_bytes(1), 100 * 8);
        assert_eq!(sum.audited_units, 8);
        // Per-phase audit claims survive as claims, one per record, and the
        // footer's residue is carried out for the verifier to bind.
        assert_eq!(sum.audit_records.len(), 8);
        assert_eq!(
            sum.audit_records[3],
            AuditRecord {
                index: 3,
                units: 4,
                audited: 1
            }
        );
        assert_eq!(sum.residue.as_deref(), Some("1234|5678"));
        let _ = std::fs::remove_file(&p);
    }

    /// The `code=` field must say when the tree it was read from was not the
    /// commit it names, and must not claim either way when it cannot tell.
    #[test]
    fn the_code_version_marks_a_dirty_tree() {
        assert_eq!(dirty_marker(Some(true)), "+dirty");
        assert_eq!(dirty_marker(Some(false)), "");
        assert_eq!(dirty_marker(None), "+dirty-unknown");

        let v = code_version();
        assert!(v.starts_with("engine-rs-"), "{v}");
        let head = v.split("git=").nth(1).expect("a git= field");
        assert!(!head.is_empty() && !head.contains(' '), "{v}");
        // Whatever this tree's state, the suffix is one of the three the
        // mapping above can produce.
        let (sha, mark) = head.split_once('+').map_or((head, ""), |(s, m)| (s, m));
        assert!(
            mark.is_empty() || mark == "dirty" || mark == "dirty-unknown",
            "{v}"
        );
        assert!(
            sha == "none" || sha.chars().all(|c| c.is_ascii_hexdigit()),
            "{v}"
        );
    }

    /// TAMPER (d): any edited byte breaks the chain, and the error names the
    /// first broken line.
    #[test]
    fn editing_any_line_breaks_the_chain() {
        let p = scratch("tamper");
        tiny_run(&p, 6);
        let text = std::fs::read_to_string(&p).unwrap();
        let lines: Vec<&str> = text.lines().collect();

        // One altered character in the *body* of a line — the header, a middle
        // phase, and the footer — each break the chain from that line on.
        for target in [1usize, 3, lines.len() - 1] {
            let mut edited = lines.clone();
            let (body, mac) = lines[target].rsplit_once(" mac=").expect("mac");
            let mut chars: Vec<char> = body.chars().collect();
            let last = chars.len() - 1;
            chars[last] = if chars[last] == 'x' { 'y' } else { 'x' };
            let broken = format!("{} mac={mac}", chars.into_iter().collect::<String>());
            edited[target] = &broken;
            let err = parse(&(edited.join("\n") + "\n")).unwrap_err();
            assert!(
                err.contains("chain broken"),
                "line {target} edit reported {err}"
            );
        }
        let _ = std::fs::remove_file(&p);
    }

    /// A chain that is internally consistent but whose *semantics* were edited
    /// — a phase digest swapped along with its mac, as a re-signer would — is
    /// still caught, because the run chain no longer follows from the digests.
    #[test]
    fn a_rechained_manifest_still_fails_the_run_chain() {
        let p = scratch("rechain");
        tiny_run(&p, 4);
        let text = std::fs::read_to_string(&p).unwrap();
        let mut records = parse(&text).unwrap();
        // Rewrite phase 2's array digest and re-mac every following line, then
        // check the semantic pass rejects it.
        for f in &mut records[3].fields {
            if f.0 == "array" {
                f.1 = hex32(&[0xab; 32]);
            }
        }
        let mut w = ManifestWriter::create(&p);
        for r in &records {
            let fields: Vec<(&str, String)> = r
                .fields
                .iter()
                .map(|(k, v)| (k.as_str(), v.clone()))
                .collect();
            w.append(&r.kind, &fields);
        }
        let text = std::fs::read_to_string(&p).unwrap();
        let parsed = parse(&text).expect("re-chained file parses");
        let err = verify(&parsed).unwrap_err();
        assert!(err.contains("chains to"), "{err}");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn truncation_and_foreign_files_are_rejected() {
        assert!(parse("").unwrap_err().contains("empty"));
        assert!(parse("hello\n").unwrap_err().contains("not a manifest"));
        let p = scratch("trunc");
        tiny_run(&p, 4);
        let text = std::fs::read_to_string(&p).unwrap();
        // A half-written last line.
        let cut = &text[..text.len() - 20];
        assert!(parse(cut).unwrap_err().contains("mac"));
        // A truncation at a line boundary is *not* an error: it is what a crash
        // leaves, and it verifies as an unfinished run.
        let lines: Vec<&str> = text.lines().collect();
        let short = lines[..lines.len() - 2].join("\n") + "\n";
        let sum = verify(&parse(&short).unwrap()).unwrap();
        assert!(!sum.finished);
        assert_eq!(sum.phase_digests.len(), 3);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_resume_must_rewind_to_a_state_the_file_records() {
        let p = scratch("resume");
        let mut w = ManifestWriter::create(&p);
        w.append(
            "run",
            &[
                ("n_cells", "3".into()),
                ("n", "4".into()),
                ("split", "2".into()),
                ("weight", "mp61".into()),
                ("slot_bytes", "8".into()),
                ("slots", "100".into()),
                ("bp_slots", "140".into()),
                ("epilogue", "deferred".into()),
                ("audit_rate", "0".into()),
                ("audit_seed", "0".into()),
                ("code", "test".into()),
            ],
        );
        let array = [0x11u8; 32];
        let mut h = blake3::Hasher::new();
        h.update(&[0u8; 32]);
        h.update(&array);
        let chain0 = *h.finalize().as_bytes();
        w.append(
            "phase",
            &[
                ("index", "0".into()),
                ("kind", "A".into()),
                ("row", "0".into()),
                ("array", hex32(&array)),
                ("written", "1120".into()),
                ("units", "1".into()),
                ("audited", "0".into()),
                ("chain", hex32(&chain0)),
            ],
        );
        // A resume to a chain the file never had.
        w.append(
            "resume",
            &[
                ("phases_done", "1".into()),
                ("chain", hex32(&[0x99u8; 32])),
                ("array", hex32(&array)),
                ("bytes_written", "1120".into()),
                ("unledgered", "0".into()),
            ],
        );
        let text = std::fs::read_to_string(&p).unwrap();
        let err = verify(&parse(&text).unwrap()).unwrap_err();
        assert!(err.contains("resume chain"), "{err}");
        let _ = std::fs::remove_file(&p);
    }

    /// A resume under a different binary must leave a trace: the `resume`
    /// record's `code=` joins the summary's list, and a same-binary resume
    /// must not inflate it.
    #[test]
    fn a_resume_records_which_binary_continued_the_run() {
        let p = scratch("resume-code");
        tiny_run(&p, 4);
        let text = std::fs::read_to_string(&p).unwrap();
        let records = parse(&text).unwrap();
        let mut w = ManifestWriter::create(&p);
        for r in &records[..records.len() - 1] {
            let fields: Vec<(&str, String)> = r
                .fields
                .iter()
                .map(|(k, v)| (k.as_str(), v.clone()))
                .collect();
            w.append(&r.kind, &fields);
        }
        let so_far = parse(&std::fs::read_to_string(&p).unwrap()).unwrap();
        let head_code = so_far[0].get("code").unwrap().to_string();
        let phase3 = so_far.iter().find(|r| r.get("index") == Some("3")).unwrap();
        let resume_fields = |code: &str| {
            vec![
                ("phases_done", "4".to_string()),
                ("chain", hex32(&phase3.digest("chain").unwrap())),
                ("array", hex32(&phase3.digest("array").unwrap())),
                ("bytes_written", (1120 + 800 + 1120 + 800).to_string()),
                ("unledgered", "0".to_string()),
                ("code", code.to_string()),
            ]
        };
        w.append("resume", &resume_fields(&head_code));
        w.append("resume", &resume_fields("engine-rs-0.1.0+git=other"));
        let sum = verify(&parse(&std::fs::read_to_string(&p).unwrap()).unwrap()).unwrap();
        assert_eq!(sum.resumes, 2);
        assert_eq!(sum.code_versions.len(), 2, "{:?}", sum.code_versions);
        assert_eq!(sum.code_versions[1], "engine-rs-0.1.0+git=other");
        let _ = std::fs::remove_file(&p);
    }

    /// The awkward crash window: the manifest line for a phase goes down, the
    /// checkpoint does not, and the resume redoes that phase. The file then
    /// holds the same phase index twice, and the second occurrence — not the
    /// first — is the one that counts.
    #[test]
    fn a_rewind_over_a_repeated_phase_verifies() {
        let p = scratch("rewind");
        tiny_run(&p, 4);
        let text = std::fs::read_to_string(&p).unwrap();
        // Cut the `final` line, rewind to 3 phases, and redo phase 3 with a
        // different digest, as a redone phase of a *different* prime would.
        let records = parse(&text).unwrap();
        let mut w = ManifestWriter::create(&p);
        for r in &records[..records.len() - 1] {
            let fields: Vec<(&str, String)> = r
                .fields
                .iter()
                .map(|(k, v)| (k.as_str(), v.clone()))
                .collect();
            w.append(&r.kind, &fields);
        }
        let after2 = parse(&std::fs::read_to_string(&p).unwrap()).unwrap();
        let phase2 = after2.iter().find(|r| r.get("index") == Some("2")).unwrap();
        let chain2 = phase2.digest("chain").unwrap();
        w.append(
            "resume",
            &[
                ("phases_done", "3".into()),
                ("chain", hex32(&chain2)),
                ("array", hex32(&phase2.digest("array").unwrap())),
                ("bytes_written", (1120 + 800 + 1120).to_string()),
                ("unledgered", "800".into()),
            ],
        );
        let array = [0x5au8; 32];
        let mut h = blake3::Hasher::new();
        h.update(&chain2);
        h.update(&array);
        let chain3 = *h.finalize().as_bytes();
        w.append(
            "phase",
            &[
                ("index", "3".into()),
                ("kind", "B".into()),
                ("row", "1".into()),
                ("array", hex32(&array)),
                ("written", "800".into()),
                ("units", "4".into()),
                ("audited", "0".into()),
                ("chain", hex32(&chain3)),
            ],
        );
        w.append(
            "final",
            &[
                ("phases", "4".into()),
                ("run_chain", hex32(&chain3)),
                ("bytes_written", (1120 + 800 + 1120 + 800).to_string()),
            ],
        );
        let sum = verify(&parse(&std::fs::read_to_string(&p).unwrap()).unwrap()).unwrap();
        assert!(sum.finished);
        assert_eq!(sum.resumes, 1);
        assert_eq!(sum.phase_digests.len(), 4);
        assert_eq!(sum.phase_digests[3], array, "the redone phase must win");
        assert_eq!(sum.run_chain, chain3);
        assert_eq!(sum.bytes_written, 1120 + 800 + 1120 + 800);
        let _ = std::fs::remove_file(&p);
    }

    /// The footer restates the last phase's digest, so it is a second
    /// authority on the same fact and has to agree with the first.
    #[test]
    fn a_final_record_that_names_the_wrong_array_is_rejected() {
        let p = scratch("final-array");
        tiny_run(&p, 4);
        let text = std::fs::read_to_string(&p).unwrap();
        let mut records = parse(&text).unwrap();
        let last = records.len() - 1;
        for f in &mut records[last].fields {
            if f.0 == "final_array" {
                f.1 = hex32(&[0x77; 32]);
            }
        }
        // `tiny_run`'s footer has no `final_array`; add one that lies.
        records[last]
            .fields
            .push(("final_array".to_string(), hex32(&[0x77; 32])));
        let mut w = ManifestWriter::create(&p);
        for r in &records {
            let fields: Vec<(&str, String)> = r
                .fields
                .iter()
                .map(|(k, v)| (k.as_str(), v.clone()))
                .collect();
            w.append(&r.kind, &fields);
        }
        let err = verify(&parse(&std::fs::read_to_string(&p).unwrap()).unwrap()).unwrap_err();
        assert!(err.contains("final_array"), "{err}");
        for n in 0..4 {
            let _ = std::fs::remove_file(p.with_extension(format!("superseded.{n}")));
        }
        let _ = std::fs::remove_file(&p);
    }

    /// Starting a fresh run in a directory that already holds one must not
    /// destroy the old run's record: array files can be recomputed, a
    /// commitment cannot.
    #[test]
    fn creating_over_a_manifest_sets_the_old_one_aside() {
        let p = scratch("supersede");
        tiny_run(&p, 4);
        let first = std::fs::read_to_string(&p).unwrap();
        let _ = ManifestWriter::create(&p);
        let aside = p.with_extension("superseded.0");
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), first);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), format!("{MAGIC}\n"));
        // And again, without clobbering the first one set aside.
        let _ = ManifestWriter::create(&p);
        assert!(p.with_extension("superseded.1").exists());
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), first);
        let _ = std::fs::remove_file(&aside);
        let _ = std::fs::remove_file(p.with_extension("superseded.1"));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn appending_picks_up_the_chain() {
        let p = scratch("append");
        tiny_run(&p, 2);
        let mut w = ManifestWriter::append_to(&p).expect("re-open");
        let before = std::fs::read_to_string(&p).unwrap();
        w.append("resume", &[("phases_done", "0".into())]);
        let after = std::fs::read_to_string(&p).unwrap();
        assert!(after.starts_with(&before));
        // The chain still parses end to end, which is what appending must not
        // break.
        assert!(parse(&after).is_ok());
        let _ = std::fs::remove_file(&p);
    }
}
