//! The `g`-code partition (TR §4.4) must be an optimisation and nothing else.
//!
//! The integrity layer of milestone M3 hashes layer arrays, so "same answer" is
//! not enough: the whole count array has to be bit-identical at every layer for
//! every thread count. Disjoint slot ownership is what buys that, and these
//! tests are what keeps it honest.

use engine_rs::{Epilogue, Mp61, ParConfig, Stats2, U256, count_paths2_par, sweep2_par_with_hook};

/// Forces the parallel path even at the small `N` the tests can afford: the
/// production default skips layers below 2^21 slots.
fn cfg(threads: usize) -> ParConfig {
    ParConfig {
        threads,
        prefix_bits: 8,
        min_slots: 1,
    }
}

/// Every layer's full array, in rank order, plus the sweep's own totals.
fn layers(n_cells: usize, mode: Epilogue, threads: usize) -> (Vec<Vec<u64>>, Mp61, Stats2) {
    let mut out = Vec::new();
    let res = sweep2_par_with_hook::<Mp61>(n_cells, mode, cfg(threads), |_, _, w, _| {
        out.push(w.iter().map(|x| x.value()).collect());
    });
    (out, res.acc, res.stats)
}

#[test]
fn arrays_are_bit_identical_for_every_thread_count() {
    for mode in [Epilogue::Deferred, Epilogue::Faithful] {
        let (want, want_acc, want_stats) = layers(10, mode, 1);
        assert!(want.len() > 200, "N = 10 should have hundreds of layers");
        for threads in [2, 4, 10, 20, 0] {
            let (got, acc, stats) = layers(10, mode, threads);
            assert_eq!(got.len(), want.len(), "{mode:?}, {threads} threads");
            for (k, (a, b)) in want.iter().zip(&got).enumerate() {
                assert_eq!(a, b, "{mode:?}, {threads} threads: layer {k} differs");
            }
            assert_eq!(acc, want_acc, "{mode:?}, {threads} threads: ACC");
            assert_eq!(stats.transitions, want_stats.transitions);
            assert_eq!(stats.peak_states, want_stats.peak_states);
            assert_eq!(stats.peak_slots, want_stats.peak_slots);
        }
    }
}

/// The serial engine is the reference the differential gate validated, so the
/// parallel one has to reproduce it layer for layer, not merely agree with
/// itself across thread counts.
#[test]
fn parallel_layers_match_the_serial_engine() {
    for n_cells in 1..=10usize {
        for mode in [Epilogue::Deferred, Epilogue::Faithful] {
            let mut want = Vec::new();
            let serial = engine_rs::sweep2_with_hook::<Mp61>(n_cells, mode, |_, _, w, _| {
                want.push(w.iter().map(|x| x.value()).collect::<Vec<_>>());
            });
            let (got, acc, stats) = layers(n_cells, mode, 20);
            assert_eq!(got, want, "N = {n_cells}, {mode:?}");
            assert_eq!(acc, serial.acc, "N = {n_cells}, {mode:?}");
            assert_eq!(stats.transitions, serial.stats.transitions);
            assert_eq!(stats.peak_states, serial.stats.peak_states);
        }
    }
}

/// `a(1)..a(13)` exactly, through the partitioned sweep.
#[test]
fn parallel_exact_a1_through_a13() {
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
    for (i, expected) in EXPECTED.iter().enumerate() {
        let got: U256 = count_paths2_par(i + 1, cfg(20));
        assert_eq!(got.to_string(), *expected, "parallel a({})", i + 1);
    }
}

/// The benchmarked range, pinned to OEIS b007764.txt entries 17..21 reduced mod
/// `2^61 - 1`. `N = 19` and `N = 20` are only reachable through this engine, so
/// this is the only place they are checked against ground truth.
#[test]
#[ignore = "slow: N = 20 is ~20 min and ~5.5 GiB"]
fn parallel_modp_a16_through_a20_match_bfile() {
    let expected = [
        (16, 1_848_341_015_513_298_621u64),
        (17, 26_012_453_882_134_253),
        (18, 374_673_072_255_655_058),
        (19, 1_451_962_770_218_514_055),
        (20, 1_756_514_607_207_840_900),
    ];
    for (n, residue) in expected {
        let got: Mp61 = count_paths2_par(n, ParConfig::default());
        assert_eq!(got.value(), residue, "parallel a({n}) mod p");
    }
}

/// The partition must survive a prefix wider or narrower than the default, and
/// the production `min_slots` fallback must not change any answer either.
#[test]
fn answers_do_not_depend_on_the_partition_shape() {
    let want: U256 = count_paths2_par(11, cfg(1));
    for prefix_bits in [1usize, 2, 4, 6, 8, 10] {
        for threads in [1usize, 20] {
            for min_slots in [1usize, 1 << 21] {
                let got: U256 = count_paths2_par(
                    11,
                    ParConfig {
                        threads,
                        prefix_bits,
                        min_slots,
                    },
                );
                assert_eq!(
                    got, want,
                    "prefix_bits {prefix_bits}, threads {threads}, min_slots {min_slots}"
                );
            }
        }
    }
    assert_eq!(want, engine_rs::count_paths2::<U256>(11));
}
