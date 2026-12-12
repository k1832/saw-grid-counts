//! Per-phase read advice must be invisible to a verifier.
//!
//! Each phase tells the kernel how it is about to read its input array —
//! `POSIX_FADV_RANDOM` for phase A, whose units are suffix windows and so touch
//! every prefix bucket at an unrelated offset, `POSIX_FADV_NORMAL` for phase B,
//! whose units are whole prefix buckets read in one span
//! (`m2disk::advise_input_reads`). `posix_fadvise` changes which blocks the
//! kernel fetches speculatively and nothing else, so the array bytes, the
//! per-bucket digests, the chain, the byte ledgers, the audit sample and the
//! residue have to be exactly what the engine produced before the advice
//! existed.
//!
//! The constants below are that engine's output for these two configurations,
//! taken from the build at commit `23c1671` before the change landed.

use std::path::PathBuf;

use engine_rs::{Mp61, Problem, RunConfig, m2disk, manifest};

/// A run directory that removes itself.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("advice-{name}-{}", std::process::id()));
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

/// The manifest with the two fields that identify the *build* rather than the
/// *computation* removed: `code=`, which carries the commit and a dirty marker,
/// and the `mac=` chain that field feeds. What is left — the run parameters,
/// every phase's array digest, `written=`, `units=`, `audited=` and the final
/// record's ledgers and residue — is the part two builds must agree on.
fn without_build_identity(text: &str) -> String {
    text.lines()
        .map(|l| {
            l.split_whitespace()
                .filter(|t| !t.starts_with("code=") && !t.starts_with("mac="))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What the pre-advice engine produced for one problem at `N = 12`.
struct Pinned {
    problem: Problem,
    chain: &'static str,
    manifest: &'static str,
    bytes_read: u64,
    bytes_written: u64,
    transitions: u64,
    units: u64,
    audited_units: u64,
}

const N_CELLS: usize = 12;

/// `saw` and `hamcycle` differ in their state family and so in their span
/// shapes; `hamcycle` counts nothing at even `N` by parity, but its 26 phases
/// move the same kind of array and are what the digests pin here.
const PINNED: [Pinned; 2] = [
    Pinned {
        problem: Problem::Saw,
        chain: "ae30b0f5b4d2bb623c723b643ee3569805c589ce9ba450e0a4ce2d9f2b24b60b",
        manifest: "e0584ef373c25faf4ebdf4bef04453b008a30495d39ea1a0b51b463ad11dfc76",
        bytes_read: 18_246_280,
        bytes_written: 17_671_888,
        transitions: 21_377_798,
        units: 416,
        audited_units: 110,
    },
    Pinned {
        problem: Problem::HamCycle,
        chain: "8109af726e018cd694f20f5631fc671add1eb7b3b664c85b68b8417a25b5ea8e",
        manifest: "c3ff917cc58d94de56573cbdf10312aac9a117aed1bf92de9e726c4cf4fbc41d",
        bytes_read: 10_649_504,
        bytes_written: 10_314_824,
        transitions: 3_752_793,
        units: 208,
        audited_units: 57,
    },
];

#[test]
fn advising_the_kernel_leaves_the_run_bit_identical() {
    for want in &PINNED {
        let tag = want.problem.tag();
        let dir = Scratch::new(&format!("{tag}-{N_CELLS}"));
        let mut cfg = RunConfig::new(N_CELLS, dir.0.clone());
        cfg.problem = want.problem;
        cfg.split = N_CELLS.div_ceil(2);
        // Small enough that a phase is cut into many units, so phase A's spans
        // are short and scattered — the shape the advice is aimed at.
        cfg.ram_cap = 1 << 18;
        cfg.audit_rate = 0.25;
        // The final manifest record names it, so it is part of what is pinned.
        cfg.keep = true;
        let out = m2disk::run::<Mp61>(&cfg, ());
        let text = std::fs::read_to_string(&out.manifest).expect("manifest");

        assert_eq!(manifest::hex32(&out.chain), want.chain, "{tag}: run hash");
        let got = blake3::hash(without_build_identity(&text).as_bytes());
        assert_eq!(
            manifest::hex32(got.as_bytes()),
            want.manifest,
            "{tag}: manifest"
        );
        assert_eq!(out.bytes_read, want.bytes_read, "{tag}: bytes read");
        assert_eq!(
            out.bytes_written, want.bytes_written,
            "{tag}: bytes written"
        );
        assert_eq!(out.transitions, want.transitions, "{tag}: transitions");
        assert_eq!(out.units, want.units, "{tag}: units");
        assert_eq!(
            out.audited_units, want.audited_units,
            "{tag}: audited units"
        );
        assert!(
            out.units >= 20,
            "{tag}: {} units is too few to scatter a phase-A read",
            out.units
        );
    }
}
