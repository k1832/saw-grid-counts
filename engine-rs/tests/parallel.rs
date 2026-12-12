//! The `g`-code partition (TR §4.4) must be an optimisation and nothing else.
//!
//! The integrity layer of milestone M3 hashes layer arrays, so "same answer" is
//! not enough: the whole count array has to be bit-identical at every layer for
//! every thread count. Disjoint slot ownership is what buys that, and these
//! tests are what keeps it honest.

use engine_rs::{
    Epilogue, Mp32, Mp61, Packed2, ParConfig, Prime32, PrimePair, Problem, Stats2, U256,
    count_paths2_par, count_paths2_par_ctx, sweep2_par_with_hook, sweep2_par_with_hook_ctx,
};

/// Forces the parallel path even at the small `N` the tests can afford: the
/// production default skips layers below 2^21 slots.
fn cfg(threads: usize) -> ParConfig {
    ParConfig {
        threads,
        prefix_bits: 8,
        min_slots: 1,
        in_place: false,
    }
}

/// [`cfg`] with the single-array update.
fn cfg_inplace(threads: usize) -> ParConfig {
    ParConfig {
        in_place: true,
        ..cfg(threads)
    }
}

/// Every layer's full array, in rank order, plus the sweep's own totals.
fn layers_with(n_cells: usize, mode: Epilogue, cfg: ParConfig) -> (Vec<Vec<u64>>, Mp61, Stats2) {
    let mut out = Vec::new();
    let res = sweep2_par_with_hook::<Mp61>(n_cells, Problem::Saw, mode, cfg, |_, _, w, _| {
        out.push(w.iter().map(|x| x.value()).collect());
    });
    (out, res.acc, res.stats)
}

fn layers(n_cells: usize, mode: Epilogue, threads: usize) -> (Vec<Vec<u64>>, Mp61, Stats2) {
    layers_with(n_cells, mode, cfg(threads))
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

/// Every layer's full array under the packed dual-residue weight.
fn packed_layers_with(
    n_cells: usize,
    mode: Epilogue,
    cfg: ParConfig,
    primes: PrimePair,
) -> (Vec<Vec<u64>>, Packed2, Stats2) {
    let mut out = Vec::new();
    let res = sweep2_par_with_hook_ctx::<Packed2>(
        n_cells,
        Problem::Saw,
        mode,
        cfg,
        primes,
        |_, _, w, _| {
            out.push(w.iter().map(|x| x.raw()).collect());
        },
    );
    (out, res.acc, res.stats)
}

fn packed_layers(
    n_cells: usize,
    mode: Epilogue,
    threads: usize,
    primes: PrimePair,
) -> (Vec<Vec<u64>>, Packed2, Stats2) {
    packed_layers_with(n_cells, mode, cfg(threads), primes)
}

/// The same bit-identity requirement for `Packed2`.
///
/// It is the mode the record-scale passes will run in, so the M3 layer-hash
/// chain needs its arrays reproducible too — and the packed word is compared
/// raw, both lanes at once, so a thread-dependent leak between lanes would show
/// up here even if each lane's final residue happened to survive.
#[test]
fn packed2_arrays_are_bit_identical_for_every_thread_count() {
    let primes = PrimePair::from_schedule(2);
    for mode in [Epilogue::Deferred, Epilogue::Faithful] {
        let (want, want_acc, want_stats) = packed_layers(10, mode, 1, primes);
        assert!(want.len() > 200, "N = 10 should have hundreds of layers");
        for threads in [2, 4, 10, 20, 0] {
            let (got, acc, stats) = packed_layers(10, mode, threads, primes);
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
    // The partition must not move a lane either: compare against the serial
    // engine's answer, which the differential gate validated.
    let serial: Packed2 = engine_rs::count_paths2_ctx(10, primes);
    assert_eq!(count_paths2_par_ctx::<Packed2>(10, cfg(20), primes), serial);
}

/// The serial engine is the reference the differential gate validated, so the
/// parallel one has to reproduce it layer for layer, not merely agree with
/// itself across thread counts.
#[test]
fn parallel_layers_match_the_serial_engine() {
    for n_cells in 1..=10usize {
        for mode in [Epilogue::Deferred, Epilogue::Faithful] {
            let mut want = Vec::new();
            let serial =
                engine_rs::sweep2_with_hook::<Mp61>(n_cells, Problem::Saw, mode, |_, _, w, _| {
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

/// The in-place sweep is a memory optimisation and nothing else.
///
/// Same bar as the thread-count test above, and for the same reason: the M3
/// hash chain will hash layer arrays, so "same answer" is not enough. The
/// reference is the double-buffered sweep on one thread — the configuration the
/// differential gate pinned to the serial engine — and the comparison is every
/// layer's whole array, at six thread counts and in both epilogues. It is also
/// the strongest check available on the single-array bookkeeping: a group that
/// zeroed a slot it did not own, or read one after another group overwrote it,
/// cannot survive a layer-by-layer comparison even when the final answer does.
#[test]
fn inplace_layers_are_bit_identical_to_double_buffered() {
    for mode in [Epilogue::Deferred, Epilogue::Faithful] {
        let (want, want_acc, want_stats) = layers(10, mode, 1);
        assert!(want.len() > 200, "N = 10 should have hundreds of layers");
        for threads in [1, 2, 4, 10, 20, 0] {
            let (got, acc, stats) = layers_with(10, mode, cfg_inplace(threads));
            assert_eq!(got.len(), want.len(), "{mode:?}, {threads} threads");
            for (k, (a, b)) in want.iter().zip(&got).enumerate() {
                assert_eq!(a, b, "in place, {mode:?}, {threads} threads: layer {k}");
            }
            assert_eq!(acc, want_acc, "in place, {mode:?}, {threads} threads: ACC");
            assert_eq!(stats.transitions, want_stats.transitions);
            assert_eq!(stats.peak_states, want_stats.peak_states);
            assert_eq!(stats.peak_slots, want_stats.peak_slots);
            assert!(
                stats.peak_scratch_slots > 0,
                "the in-place sweep must have used scratch"
            );
        }
    }
}

/// The serial in-place path, which snapshots a whole layer instead of a group.
///
/// `min_slots` above the array size forces it at every layer; the production
/// default only reaches it below `N = 15`.
#[test]
fn inplace_serial_layers_are_bit_identical_to_double_buffered() {
    for n_cells in 1..=10usize {
        for mode in [Epilogue::Deferred, Epilogue::Faithful] {
            let (want, want_acc, want_stats) = layers(n_cells, mode, 1);
            let serial = ParConfig {
                min_slots: usize::MAX,
                ..cfg_inplace(20)
            };
            let (got, acc, stats) = layers_with(n_cells, mode, serial);
            assert_eq!(got, want, "serial in place, N = {n_cells}, {mode:?}");
            assert_eq!(acc, want_acc, "serial in place, N = {n_cells}, {mode:?}");
            assert_eq!(stats.transitions, want_stats.transitions);
            assert_eq!(stats.peak_states, want_stats.peak_states);
            assert_eq!(stats.peak_slots, want_stats.peak_slots);
        }
    }
}

/// The same bit-identity requirement for the packed dual-residue weight, which
/// is what the record-scale passes run.
#[test]
fn packed2_inplace_layers_are_bit_identical_to_double_buffered() {
    let primes = PrimePair::from_schedule(2);
    for mode in [Epilogue::Deferred, Epilogue::Faithful] {
        let (want, want_acc, want_stats) = packed_layers(10, mode, 1, primes);
        for threads in [1, 2, 4, 10, 20, 0] {
            let (got, acc, stats) = packed_layers_with(10, mode, cfg_inplace(threads), primes);
            assert_eq!(got.len(), want.len(), "{mode:?}, {threads} threads");
            for (k, (a, b)) in want.iter().zip(&got).enumerate() {
                assert_eq!(a, b, "in place, {mode:?}, {threads} threads: layer {k}");
            }
            assert_eq!(acc, want_acc, "in place, {mode:?}, {threads} threads: ACC");
            assert_eq!(stats.transitions, want_stats.transitions);
            assert_eq!(stats.peak_states, want_stats.peak_states);
            assert_eq!(stats.peak_slots, want_stats.peak_slots);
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

/// OEIS b007764.txt entries 22 and 23, i.e. `a(21)` and `a(22)` here: the two
/// in-RAM sizes stage M1-A added. `N = 22` allocates ~45 GB (2.79e9 slots,
/// double-buffered at 8 B), so this needs a machine with 64 GB and nothing else
/// running: `cargo test --release -- --ignored --test-threads 1`.
///
/// `count_paths2_par` discards the sweep statistics, so the Motzkin array-size
/// identity is not re-checked here; `src/bin/tables.rs` and `src/bin/bench2.rs`
/// assert it, and `bench2` is what produced these two residues.
#[test]
#[ignore = "slow: N = 21 is ~15 min / 16 GB, N = 22 is ~45 min / 45 GB"]
fn parallel_modp_a21_a22_match_bfile() {
    let expected = [
        (21, 1_868_500_377_076_981_210u64),
        (22, 2_043_572_129_115_479_458),
    ];
    for (n, residue) in expected {
        let got: Mp61 = count_paths2_par(n, ParConfig::default());
        assert_eq!(got.value(), residue, "parallel a({n}) mod p");
    }
}

/// The same two sizes through the packed dual-residue mode, both lanes against
/// the b-file. Schedule pass 0, i.e. the two largest primes below 2^31.
#[test]
#[ignore = "slow: N = 21 is ~15 min / 16 GB, N = 22 is ~50 min / 45 GB"]
fn packed2_a21_a22_match_bfile() {
    // b007764.txt entries 22 and 23 reduced mod 2^31 - 1 and mod 2147483629.
    let expected = [
        (21, 1_511_748_870u32, 865_145_114u32),
        (22, 1_976_418_041, 892_073_105),
    ];
    let primes = PrimePair::from_schedule(0);
    assert_eq!(
        (primes.p0.value(), primes.p1.value()),
        (2_147_483_647, 2_147_483_629)
    );
    for (n, lane0, lane1) in expected {
        let got: Packed2 = count_paths2_par_ctx(n, ParConfig::default(), primes);
        assert_eq!(got.lanes(), (lane0, lane1), "packed a({n})");
    }
}

/// The in-place production configuration: `prefix_bits` at its `(n - 1) / 2`
/// cap, which is what keeps the per-thread scratch to a fraction of the array.
fn production_inplace(n_cells: usize) -> ParConfig {
    ParConfig {
        threads: 20,
        prefix_bits: n_cells / 2,
        in_place: true,
        ..ParConfig::default()
    }
}

/// `N = 22` mod `2^61 - 1` through the single-array sweep: the same residue as
/// `parallel_modp_a21_a22_match_bfile` in half the memory.
#[test]
#[ignore = "slow: ~40 min, ~30 GiB (22.3 GB array + ~8 GB of scratch)"]
fn inplace_modp_a22_matches_bfile() {
    let got: Mp61 = count_paths2_par(22, production_inplace(22));
    assert_eq!(
        got.value(),
        2_043_572_129_115_479_458,
        "in-place a(22) mod p"
    );
}

/// OEIS b007764.txt entry 24, i.e. `a(23)` here — the largest `a(N)` this
/// engine has computed, and the largest that fits 64 GB at all.
///
/// 7913642086 slots at 4 bytes is a 31.7 GB array; double-buffered that is
/// 63 GB before the tables, so this size exists only in place. Two schedule
/// primes, run as two independent passes, each checked against the b-file
/// value reduced — the same cross-check every stage has used, at the size
/// where it starts being the only one available.
#[test]
#[ignore = "very slow: two passes of ~3 h each at ~42 GiB"]
fn inplace_mp32_a23_matches_bfile() {
    let expected = [(0usize, 841_092_703u32), (1, 1_116_629_549)];
    for (index, residue) in expected {
        let p = Prime32::from_schedule(index);
        let got: Mp32 = count_paths2_par_ctx(23, production_inplace(23), p);
        assert_eq!(got.value(), residue, "in-place a(23) mod {}", p.value());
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
                for in_place in [false, true] {
                    let got: U256 = count_paths2_par(
                        11,
                        ParConfig {
                            threads,
                            prefix_bits,
                            min_slots,
                            in_place,
                        },
                    );
                    assert_eq!(
                        got, want,
                        "prefix_bits {prefix_bits}, threads {threads}, \
                         min_slots {min_slots}, in_place {in_place}"
                    );
                }
            }
        }
    }
    assert_eq!(want, engine_rs::count_paths2::<U256>(11));
}
