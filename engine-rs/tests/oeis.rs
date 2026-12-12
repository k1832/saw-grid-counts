//! Ground truth for A007764 in this project's indexing: `a(N)` counts
//! corner-to-corner self-avoiding paths on an `N x N` grid of cells.
//!
//! Every value below was produced by the validated `engine.py` reference and
//! independently cross-checked against the OEIS b-file b007764.txt, whose
//! index `n` lists the `n x n` *vertex* grid and therefore equals `a(n - 1)`
//! here.

use engine_rs::{Epilogue, Mp61, P61, U256, count_paths, count_paths2, state_space, sweep2};

/// `a(1)` .. `a(13)`.
const EXPECTED: [&str; 13] = [
    "2",
    "12",
    "184",
    "8512",
    "1262816",
    "575780564",
    "789360053252",
    "3266598486981642",
    "41044208702632496804",
    "1568758030464750013214100",
    "182413291514248049241470885236",
    "64528039343270018963357185158482118",
    "69450664761521361664274701548907358996488",
];

#[test]
fn exact_a1_through_a13() {
    for (i, expected) in EXPECTED.iter().enumerate() {
        let n = i + 1;
        let got: U256 = count_paths(n);
        assert_eq!(got.to_string(), *expected, "a({n})");
    }
}

#[test]
fn u128_agrees_with_u256_through_a12() {
    // a(13) = 6.9e40 exceeds u128::MAX = 3.4e38, so u128 stops at a(12).
    for (i, expected) in EXPECTED.iter().take(12).enumerate() {
        let got: u128 = count_paths(i + 1);
        assert_eq!(got.to_string(), *expected, "a({})", i + 1);
    }
}

#[test]
fn modp_agrees_with_exact() {
    for (i, expected) in EXPECTED.iter().take(11).enumerate() {
        let n = i + 1;
        let exact: u128 = expected.parse().expect("decimal");
        let got: Mp61 = count_paths(n);
        assert_eq!(
            got.value(),
            (exact % u128::from(P61)) as u64,
            "a({n}) mod p"
        );
    }
}

#[test]
fn modp_a9_matches_reduced_exact() {
    // Spot check pinned to the value the Python reference reports for N = 9.
    let got: Mp61 = count_paths(9);
    assert_eq!(got.value(), 1_844_877_545_999_699_637);

    let exact: u128 = 41_044_208_702_632_496_804;
    assert_eq!(got.value(), (exact % u128::from(P61)) as u64);
}

#[test]
fn peak_state_counts_match_reference_table() {
    // Exact peak live mate-state counts recorded in CLAUDE.md section 4.
    let expected = [(4, 54), (5, 136), (6, 348), (7, 904), (8, 2377), (9, 6316)];
    for (n, peak) in expected {
        let res = engine_rs::sweep::<Mp61>(&engine_rs::SweepConfig::corner_to_corner(n));
        assert_eq!(res.stats.peak_states, peak, "peak states at N = {n}");
    }
}

// ---------------------------------------------------------------------------
// Stage M0b: the same ground truth through the compact engine.
// ---------------------------------------------------------------------------

#[test]
fn compact_exact_a1_through_a13() {
    for (i, expected) in EXPECTED.iter().enumerate() {
        let n = i + 1;
        let got: U256 = count_paths2(n);
        assert_eq!(got.to_string(), *expected, "engine2 a({n})");
    }
}

#[test]
fn compact_faithful_epilogue_exact_a1_through_a13() {
    for (i, expected) in EXPECTED.iter().enumerate() {
        let n = i + 1;
        let got: U256 = sweep2(n, Epilogue::Faithful).acc;
        assert_eq!(got.to_string(), *expected, "engine2 (faithful) a({n})");
    }
}

/// The 1x1 vertex grid (`s == t`) is outside what the frontier DP models; both
/// engines must agree on the degenerate answer rather than one of them panicking.
#[test]
fn both_engines_return_zero_at_n0() {
    assert_eq!(count_paths::<U256>(0).to_string(), "0");
    assert_eq!(count_paths2::<U256>(0).to_string(), "0");
    assert_eq!(sweep2::<U256>(0, Epilogue::Faithful).acc.to_string(), "0");
}

#[test]
fn compact_modp_agrees_with_exact() {
    for (i, expected) in EXPECTED.iter().take(11).enumerate() {
        let n = i + 1;
        let exact: u128 = expected.parse().expect("decimal");
        let got: Mp61 = count_paths2(n);
        assert_eq!(
            got.value(),
            (exact % u128::from(P61)) as u64,
            "a({n}) mod p"
        );
    }
}

/// The count array is `M_{n+1} - M_{n-1}` exactly, for every `N` — the closed
/// form is a free integrity check on the encoding (TR eq. 4).
#[test]
fn compact_array_size_matches_the_closed_form() {
    for n in 1..=13usize {
        let res = sweep2::<Mp61>(n, Epilogue::Deferred);
        assert_eq!(
            res.stats.peak_slots as u128,
            state_space(n),
            "count array at N = {n}"
        );
    }
}

/// Peak live compact states, and the ratio against the M0a mate encoding that
/// `lit/iwashita-2013.md` predicts (~1.27, drifting down).
#[test]
fn compact_peak_live_states() {
    let expected = [(4, 42), (5, 106), (6, 272), (7, 708), (8, 1865), (9, 4963)];
    for (n, peak) in expected {
        let res = sweep2::<Mp61>(n, Epilogue::Deferred);
        assert_eq!(res.stats.peak_states, peak, "peak live states at N = {n}");
        assert_eq!(res.stats.peak_states as u128, state_space(n));
    }
}

/// Covers the benchmark range. Minutes of work, so it is opt-in:
/// `cargo test --release -- --ignored`.
#[test]
#[ignore = "slow: a(14)..a(16) take minutes"]
fn modp_a14_through_a16_match_bfile() {
    // OEIS b007764.txt entries 15, 16, 17 reduced mod 2^61 - 1.
    let expected = [
        (14, 295_786_244_304_242_272u64),
        (15, 1_043_373_448_493_361_472),
        (16, 1_848_341_015_513_298_621),
    ];
    for (n, residue) in expected {
        let got: Mp61 = count_paths(n);
        assert_eq!(got.value(), residue, "a({n}) mod p");
    }
}

/// OEIS b007764.txt entries 15..21 reduced mod `2^61 - 1`, i.e. `a(14)..a(20)`
/// in this project's indexing. `tests/parallel.rs` is a separate crate and
/// carries its own copy of the tail of this list.
const BFILE_RESIDUES: [(usize, u64); 7] = [
    (14, 295_786_244_304_242_272),
    (15, 1_043_373_448_493_361_472),
    (16, 1_848_341_015_513_298_621),
    (17, 26_012_453_882_134_253),
    (18, 374_673_072_255_655_058),
    (19, 1_451_962_770_218_514_055),
    (20, 1_756_514_607_207_840_900),
];

/// The serial `bench2` range through the compact engine, pinned to the b-file.
/// `N = 17` and `N = 18` are beyond what M0a can check in reasonable time; the
/// parallel engine carries `N = 19` and `N = 20` (`tests/parallel.rs`).
#[test]
#[ignore = "slow: covers the benchmark range, ~10 min and ~700 MiB"]
fn compact_modp_a14_through_a18_match_bfile() {
    for (n, residue) in BFILE_RESIDUES.iter().take(5) {
        let got: Mp61 = count_paths2(*n);
        assert_eq!(got.value(), *residue, "engine2 a({n}) mod p");
    }
}
