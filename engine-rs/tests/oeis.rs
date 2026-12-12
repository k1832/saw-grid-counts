//! Ground truth for A007764 in this project's indexing: `a(N)` counts
//! corner-to-corner self-avoiding paths on an `N x N` grid of cells.
//!
//! Every value below was produced by the validated `engine.py` reference and
//! independently cross-checked against the OEIS b-file b007764.txt, whose
//! index `n` lists the `n x n` *vertex* grid and therefore equals `a(n - 1)`
//! here.

use engine_rs::{Mp61, P61, U256, count_paths};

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
