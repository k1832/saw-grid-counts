//! Ground truth for A007764 in this project's indexing: `a(N)` counts
//! corner-to-corner self-avoiding paths on an `N x N` grid of cells.
//!
//! Every value below was produced by the validated `engine.py` reference and
//! independently cross-checked against the OEIS b-file b007764.txt, whose
//! index `n` lists the `n x n` *vertex* grid and therefore equals `a(n - 1)`
//! here.

use engine_rs::{
    Epilogue, Mp32, Mp61, P61, Packed2, Prime32, PrimePair, Problem, U256, count_paths,
    count_paths2, count_paths2_ctx, state_space, sweep2,
};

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
    // Exact peak live mate-state counts, measured with engine.py.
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
        let got: U256 = sweep2(n, Problem::Saw, Epilogue::Faithful).acc;
        assert_eq!(got.to_string(), *expected, "engine2 (faithful) a({n})");
    }
}

/// The 1x1 vertex grid (`s == t`) is outside what the frontier DP models; both
/// engines must agree on the degenerate answer rather than one of them panicking.
#[test]
fn both_engines_return_zero_at_n0() {
    assert_eq!(count_paths::<U256>(0).to_string(), "0");
    assert_eq!(count_paths2::<U256>(0).to_string(), "0");
    assert_eq!(
        sweep2::<U256>(0, Problem::Saw, Epilogue::Faithful)
            .acc
            .to_string(),
        "0"
    );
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
        let res = sweep2::<Mp61>(n, Problem::Saw, Epilogue::Deferred);
        assert_eq!(
            res.stats.peak_slots as u128,
            state_space(Problem::Saw, n),
            "count array at N = {n}"
        );
    }
}

/// Peak live compact states. They equal Iwashita et al.'s closed form
/// (TCS-TR-A-13-64, eq. 4); the M0a mate encoding's peaks are ~1.27x larger,
/// drifting down.
#[test]
fn compact_peak_live_states() {
    let expected = [(4, 42), (5, 106), (6, 272), (7, 708), (8, 1865), (9, 4963)];
    for (n, peak) in expected {
        let res = sweep2::<Mp61>(n, Problem::Saw, Epilogue::Deferred);
        assert_eq!(res.stats.peak_states, peak, "peak live states at N = {n}");
        assert_eq!(res.stats.peak_states as u128, state_space(Problem::Saw, n));
    }
}

// ---------------------------------------------------------------------------
// Stage M1-A: the packed dual-residue mode.
// ---------------------------------------------------------------------------

/// Each lane of a packed sweep must be *exactly* the sweep that mode would have
/// run on its own prime — a whole-sweep version of the unit test in
/// `weight::tests::packed_lanes_are_independent_of_each_other`, so a leak that
/// only shows up after millions of adds still gets caught.
#[test]
fn packed2_lanes_equal_single_prime_sweeps() {
    for pass in [0usize, 3, 7] {
        let primes = PrimePair::from_schedule(pass);
        for n in 1..=11usize {
            let packed: Packed2 = count_paths2_ctx(n, primes);
            let (lo, hi) = packed.lanes();
            let want_lo: Mp32 = count_paths2_ctx(n, primes.p0);
            let want_hi: Mp32 = count_paths2_ctx(n, primes.p1);
            assert_eq!(lo, want_lo.value(), "pass {pass}, lane 0, a({n})");
            assert_eq!(hi, want_hi.value(), "pass {pass}, lane 1, a({n})");
        }
    }
}

/// `a(1)..a(13)` reduced mod each lane prime, against the exact ground truth.
#[test]
fn packed2_reconstructs_a1_through_a13_per_lane() {
    for pass in [0usize, 5] {
        let primes = PrimePair::from_schedule(pass);
        for (i, expected) in EXPECTED.iter().enumerate() {
            let n = i + 1;
            let exact = U256::from_dec_str(expected).expect("decimal");
            let (lo, hi) = count_paths2_ctx::<Packed2>(n, primes).lanes();
            assert_eq!(
                u64::from(lo),
                exact.rem_small(u64::from(primes.p0.value())),
                "pass {pass}, lane 0, a({n})"
            );
            assert_eq!(
                u64::from(hi),
                exact.rem_small(u64::from(primes.p1.value())),
                "pass {pass}, lane 1, a({n})"
            );
        }
    }
}

/// Lane independence stated over the engine rather than over one add: changing
/// only lane 1's prime must leave lane 0's whole-sweep residue untouched, and
/// vice versa.
///
/// Mutation that fails here (verified): reducing either lane by the other's
/// prime. Dropping a lane's conditional subtract does *not* fail this test —
/// it corrupts both lanes together, so the two runs still agree — which is why
/// `packed2_lanes_equal_single_prime_sweeps` and the `weight` unit tests, which
/// compare against an absolute reference, are the ones that catch it.
#[test]
fn packed2_lanes_do_not_influence_each_other_across_a_sweep() {
    let s = engine_rs::prime_schedule(3);
    let pair_a = PrimePair::new(s[0], s[1]);
    let pair_b = PrimePair::new(s[0], s[2]);
    let pair_c = PrimePair::new(s[2], s[1]);
    for n in 1..=11usize {
        let a = count_paths2_ctx::<Packed2>(n, pair_a).lanes();
        let b = count_paths2_ctx::<Packed2>(n, pair_b).lanes();
        let c = count_paths2_ctx::<Packed2>(n, pair_c).lanes();
        assert_eq!(a.0, b.0, "lane 0 moved when lane 1's prime changed, a({n})");
        assert_eq!(a.1, c.1, "lane 1 moved when lane 0's prime changed, a({n})");
        // Once `a(N)` is past 2^31 the two lanes carry genuinely different
        // residues, so the equalities above are not vacuous.
        if n >= 7 {
            assert_ne!(a.0, a.1, "a({n})");
        }
    }
}

/// The single-prime mode is the reference the lanes are held to, so it gets its
/// own tie to ground truth.
#[test]
fn mp32_agrees_with_exact() {
    for index in [0usize, 1, 9] {
        let p = Prime32::from_schedule(index);
        for (i, expected) in EXPECTED.iter().enumerate() {
            let n = i + 1;
            let exact = U256::from_dec_str(expected).expect("decimal");
            let got: Mp32 = count_paths2_ctx(n, p);
            assert_eq!(
                u64::from(got.value()),
                exact.rem_small(u64::from(p.value())),
                "prime {} , a({n})",
                p.value()
            );
        }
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
