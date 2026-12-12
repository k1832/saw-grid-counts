//! `src/bin/hamref.rs`, the independent plug DP, against the OEIS b-files and
//! against the main compact engine.
//!
//! Ground truth is b-files and nothing else (`CLAUDE.md` §6d). All three carry
//! stray leading whitespace, hence the whitespace split.
//!
//! Indexing, which differs per sequence and per engine:
//!
//! - `hamref`'s `w` is **vertices** per side; the compact engine's `N` is
//!   **cells**, so `N = w - 1`;
//! - `lit/b003763.txt` is indexed by half the vertices per side, so its entry
//!   `k` is `w = 2k`;
//! - `lit/b121788.txt` is indexed by cells, i.e. by `w - 1`, and counts
//!   corner-to-corner paths of *maximum* length — Hamiltonian only at odd `w`;
//! - `lit/b096969.txt` is indexed by `w` and counts *directed* Hamiltonian
//!   paths with free endpoints, i.e. twice what `hamref free` counts.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use engine_rs::{
    Epilogue, Mp32, ParConfig, Prime32, PrimePair, Problem, U256, Weight, sweep2_par_ctx,
};

/// `lit/<name>` as `(index, decimal value)` pairs.
fn bfile_value(name: &str, index: usize) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root above engine-rs")
        .join("lit")
        .join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .lines()
        .find_map(|line| {
            let mut cols = line.split_whitespace();
            let listed: usize = cols.next()?.parse().ok()?;
            if listed == index { cols.next() } else { None }
        })
        .unwrap_or_else(|| panic!("{name} has no entry {index}"))
        .to_string()
}

/// The binary's `key value` report lines.
fn hamref(args: &[&str]) -> BTreeMap<String, String> {
    let out = Command::new(env!("CARGO_BIN_EXE_hamref"))
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("running hamref {args:?}: {e}"));
    assert!(
        out.status.success(),
        "hamref {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("utf-8 output")
        .lines()
        .map(|line| {
            let (key, value) = line
                .split_once(' ')
                .unwrap_or_else(|| panic!("unparsable report line {line:?}"));
            (key.to_string(), value.to_string())
        })
        .collect()
}

/// The exact count, as printed.
fn exact(variant: &str, w: usize) -> String {
    hamref(&[variant, &w.to_string()])["answer"].clone()
}

/// A003763: Hamiltonian cycles on the `w x w` vertex grid, `w = 2k`.
///
/// At odd `w` the grid is bipartite with an odd number of vertices, so the two
/// colour classes differ in size and no cycle can alternate all the way round.
#[test]
fn cycle_counts_match_b003763() {
    for w in 2..=12usize {
        let got = exact("cycle", w);
        if w.is_multiple_of(2) {
            assert_eq!(
                got,
                bfile_value("b003763.txt", w / 2),
                "A003763({}) ",
                w / 2
            );
        } else {
            assert_eq!(
                got, "0",
                "w = {w} vertices per side: parity forbids a cycle"
            );
        }
    }
}

/// A001184 = A121788 at even cell counts: corner-to-corner Hamiltonian paths on
/// the `w x w` vertex grid, `w` odd.
///
/// At even `w` both corners take the same colour of the bipartition while the
/// vertex count is even, so a Hamiltonian path — which has to end on the other
/// colour — cannot exist. The b-file's entry there is a strictly larger count of
/// paths one vertex short, which is why it is not compared against.
#[test]
fn corner_counts_match_b121788() {
    for w in 2..=11usize {
        let got = exact("corner", w);
        if w.is_multiple_of(2) {
            assert_eq!(got, "0", "w = {w}: parity forbids a Hamiltonian path");
        } else {
            let listed = bfile_value("b121788.txt", w - 1);
            assert_eq!(got, listed, "A121788({})", w - 1);
        }
    }
}

/// A096969: Hamiltonian paths with free endpoints, counted with a direction.
/// The DP counts each path once, so the b-file entry is twice its answer.
#[test]
fn free_counts_match_b096969() {
    for w in 2..=8usize {
        let got = U256::from_dec_str(&exact("free", w)).expect("decimal answer");
        let mut doubled = got;
        doubled.add_assign(&got, ());
        assert_eq!(
            doubled.to_string(),
            bfile_value("b096969.txt", w),
            "A096969({w})"
        );
    }
}

/// The point of the whole binary (`CLAUDE.md` §8): the same residue out of two
/// implementations that share no transition code.
///
/// The schedule indices are the two lanes of one `packed2` pass, so these are
/// residues a record run actually prints.
#[test]
fn residues_match_the_compact_engine() {
    let pass = PrimePair::from_schedule(2);
    assert_eq!(
        Prime32::from_schedule(4),
        pass.p0,
        "lane 0 of packed2 pass 2"
    );
    assert_eq!(
        Prime32::from_schedule(5),
        pass.p1,
        "lane 1 of packed2 pass 2"
    );

    for (variant, problem, w, index) in [
        ("corner", Problem::HamPath, 11usize, 4usize),
        ("cycle", Problem::HamCycle, 12, 5),
    ] {
        let prime = Prime32::from_schedule(index);
        let report = hamref(&[
            variant,
            &w.to_string(),
            "--mod-schedule",
            &index.to_string(),
        ]);
        assert_eq!(report["prime"], prime.value().to_string());

        // The compact engine counts cells: N = w - 1.
        let cfg = ParConfig {
            threads: 2,
            ..ParConfig::default()
        };
        let want = sweep2_par_ctx::<Mp32>(w - 1, problem, Epilogue::Deferred, cfg, prime).acc;
        assert_eq!(
            report["answer"],
            want.value().to_string(),
            "{variant} w = {w} mod {} against {problem:?} N = {}",
            prime.value(),
            w - 1
        );

        let reduced = U256::from_dec_str(&exact(variant, w))
            .expect("decimal answer")
            .rem_small(u64::from(prime.value()));
        assert_eq!(
            report["answer"],
            reduced.to_string(),
            "{variant} w = {w}: residue mode disagrees with the exact count"
        );
    }
}
