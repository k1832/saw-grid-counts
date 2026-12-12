//! The M2 schedule gate.
//!
//! `notes/m2-bucketing-for-review.md` (v2) claims a grid row can be run as two
//! phases over RAM-sized units — suffix-bucket pairs, then prefix buckets —
//! with no cross-unit traffic and no shuffle pass. The claim passed adversarial
//! review on paper (`notes/m2-bucketing-review2-gemini.md`). These tests are
//! the computational check of it.
//!
//! Three things are gated, in increasing order of strength:
//!
//! 1. The final answer matches [`engine_rs::sweep2`] and the OEIS constants.
//! 2. The **whole population** matches the ordinary sweep's at every grid-row
//!    boundary, for every split column — which is what says the phase split
//!    reordered execution across units without disturbing the per-state layer
//!    order.
//! 3. The isolation `assert!`s inside [`engine_rs::m2proto`] never fire. They
//!    are release asserts, so a schedule that secretly needed a foreign state
//!    would panic here rather than quietly produce the right total.
//!
//! Plus the review's Q1 case table for the straddling layer `Right(j-1, j)`,
//! the one layer whose write footprint crosses the split.

use std::collections::BTreeMap;

use engine_rs::m2proto::{keys, run_split_with_hook, unit_sizes};
use engine_rs::state2::{CLOSE, Compact, DOT, OPEN, elide, sym, with_sym};
use engine_rs::{
    Epilogue, HalfTables, Indexer, Layer, Mp61, Op2, Problem, Store, Succ2, U256, Unit, Weight,
    expand2, layer_plan, phase_cut, prefix_key, row_spans, suffix_key, sweep2_with_hook_ctx,
};

/// `a(1)` .. `a(11)`, the range the schedule gate covers.
const EXPECTED: [&str; 11] = [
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
];

// ---------------------------------------------------------------------------
// Gate 1-3: bit identity against the ordinary sweep, at every split
// ---------------------------------------------------------------------------

/// Population of one layer as a state -> weight map, zeros dropped.
fn population<W: Weight>(ix: &Indexer, w: &[W]) -> BTreeMap<Compact, W> {
    let zero = W::default();
    let mut out = BTreeMap::new();
    ix.for_each(|rank, st| {
        let v = &w[rank as usize];
        if *v != zero {
            out.insert(st, v.clone());
        }
    });
    out
}

/// The ordinary sweep's population at every grid-row boundary, its answer, and
/// its transition count.
fn reference<W: Weight + Send + Sync>(
    n_cells: usize,
    ctx: W::Ctx,
) -> (Vec<BTreeMap<Compact, W>>, W, u64) {
    let n = n_cells + 1;
    let plan = layer_plan(n, Problem::Saw, Epilogue::Deferred);
    let ends: Vec<usize> = row_spans(&plan, n).iter().map(|r| r.end).collect();
    let mut rows: Vec<BTreeMap<Compact, W>> = Vec::new();
    let res = sweep2_with_hook_ctx::<W>(
        n_cells,
        Problem::Saw,
        Epilogue::Deferred,
        ctx,
        |k, ix, w, _| {
            if ends.contains(&k) {
                rows.push(population(ix, w));
            }
        },
    );
    assert_eq!(rows.len(), n, "one snapshot per grid row");
    (rows, res.acc, res.stats.transitions)
}

/// Runs every legal split of one `N` and compares against the ordinary sweep.
fn check_all_splits(n_cells: usize) {
    let n = n_cells + 1;
    let (ref_rows_p, ref_acc_p, ref_trans_p) = reference::<Mp61>(n_cells, ());
    let (ref_rows_x, ref_acc_x, ref_trans_x) = reference::<U256>(n_cells, ());
    // Checked before the early return below, so that the `N = 1, 2` cases —
    // which have no legal split — still assert something.
    assert_eq!(
        ref_acc_x.to_string(),
        EXPECTED[n_cells - 1],
        "reference a({n_cells})"
    );
    if n < 4 {
        // `2 ..= n - 2` is empty: there is nothing to split.
        return;
    }

    for j in 2..=n - 2 {
        let mut seen = 0usize;
        let got = run_split_with_hook::<Mp61>(n_cells, j, (), |r, pop| {
            assert_eq!(
                *pop, ref_rows_p[r],
                "N {n_cells}, j {j}, row {r} population"
            );
            seen += 1;
        });
        assert_eq!(seen, n, "N {n_cells}, j {j}: rows visited");
        assert_eq!(got.acc, ref_acc_p, "N {n_cells}, j {j}: a(N) mod p");
        assert_eq!(
            got.stats.transitions, ref_trans_p,
            "N {n_cells}, j {j}: transition count"
        );
        assert_eq!(
            got.complete_acc,
            Mp61::default(),
            "N {n_cells}, j {j}: Deferred must never absorb a Complete"
        );

        let mut seen = 0usize;
        let got = run_split_with_hook::<U256>(n_cells, j, (), |r, pop| {
            assert_eq!(
                *pop, ref_rows_x[r],
                "N {n_cells}, j {j}, row {r} population"
            );
            seen += 1;
        });
        assert_eq!(seen, n, "N {n_cells}, j {j}: rows visited");
        assert_eq!(got.acc, ref_acc_x, "N {n_cells}, j {j}: exact a(N)");
        assert_eq!(
            got.acc.to_string(),
            EXPECTED[n_cells - 1],
            "N {n_cells}, j {j}: a({n_cells})"
        );
        assert_eq!(got.stats.transitions, ref_trans_x);
    }
}

macro_rules! split_gate {
    ($($name:ident => $n:expr),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                check_all_splits($n);
            }
        )*
    };
}

split_gate! {
    bit_identity_n1 => 1,
    bit_identity_n2 => 2,
    bit_identity_n3 => 3,
    bit_identity_n4 => 4,
    bit_identity_n5 => 5,
    bit_identity_n6 => 6,
    bit_identity_n7 => 7,
    bit_identity_n8 => 8,
    bit_identity_n9 => 9,
    bit_identity_n10 => 10,
    bit_identity_n11 => 11,
}

// ---------------------------------------------------------------------------
// Q1: the straddling layer Right(j-1, j)
// ---------------------------------------------------------------------------

/// Builds a width-`n` code from a `.()` string, slot 0 leftmost.
fn code_of(s: &str) -> u64 {
    let mut code = 0u64;
    for (i, ch) in s.chars().enumerate() {
        let sy = match ch {
            '.' => DOT,
            '(' => OPEN,
            ')' => CLOSE,
            _ => panic!("bad slot symbol {ch}"),
        };
        code = with_sym(code, i, sy);
    }
    code
}

/// The plan's `Right(j-1, j)` layer with the marker at `j - 1`.
///
/// A row opens with the marker clear, so at `j = 1` the straddler is the row's
/// first layer and carries `bp_in = None`.
fn straddle_layer(n: usize, j: usize) -> Layer {
    let plan = layer_plan(n, Problem::Saw, Epilogue::Deferred);
    let want = Op2::Right { i: j - 1 };
    plan.iter()
        .find(|l| l.op == want && l.bp_in == Some(j - 1))
        .or_else(|| plan.iter().find(|l| l.op == want))
        .copied()
        .expect("every row has a right edge at (j-1, j)")
}

/// One row of the review's Q1 table.
struct Case {
    name: &'static str,
    /// Input code, `.()` rendering, slot 0 leftmost.
    input: &'static str,
    blocked: bool,
    /// Expected take-branch successor, or `None` when the take is rejected.
    take: Option<&'static str>,
}

/// The Q1 case table at `n = 8`, `j = 4`, so the straddle is `Right(3, 4)`.
///
/// Every legal case must leave the suffix key changed in bit `g(j)` only, with
/// `g(j+1 .. n-1)` untouched — including the two merge cases whose far-end flip
/// lands away from the active columns.
#[test]
fn q1_straddle_case_table() {
    const N: usize = 8;
    const J: usize = 4;
    let layer = straddle_layer(N, J);
    assert_eq!(layer.bp_in, Some(J - 1));
    assert_eq!(layer.bp_out, Some(J));

    let cases = [
        Case {
            name: "(., .) -> ((, ))",
            input: ").......",
            blocked: false,
            take: Some(")..()..."),
        },
        Case {
            name: "(., endpoint) -> (endpoint, .)",
            input: ")...(.).",
            blocked: false,
            take: Some(")..(..)."),
        },
        Case {
            name: "(endpoint, .) -> (., endpoint)",
            input: ")(.)....",
            blocked: false,
            take: Some(")(..)..."),
        },
        Case {
            name: "((, () -> merge; partner `)` at k > j flips to `(`",
            input: ")..(()).",
            blocked: false,
            take: Some(")....()."),
        },
        Case {
            name: "(), )) -> merge; partner `(` at k < j-1 flips to `)`",
            input: ")(())...",
            blocked: false,
            take: Some(")()....."),
        },
        Case {
            name: "((, )) adjacent matched -> cycle, rejected",
            input: ")..()...",
            blocked: false,
            take: None,
        },
        Case {
            name: "(), () opposite matched -> merge, no far-end flip",
            input: ").()()..",
            blocked: false,
            take: Some(").(..).."),
        },
        Case {
            name: "(terminal `)`, `(`) -> merge onto the terminal fragment",
            input: "...)()..",
            blocked: false,
            take: Some(".....).."),
        },
        Case {
            name: "blocked input at j-1 -> rejected",
            input: ").......",
            blocked: true,
            take: None,
        },
    ];

    for case in &cases {
        check_case(&layer, N, J, case);
    }
}

fn check_case(layer: &Layer, n: usize, j: usize, case: &Case) {
    assert_eq!(case.input.len(), n, "{}: input width", case.name);
    let st = Compact::new(code_of(case.input), case.blocked);
    if case.blocked {
        assert_eq!(sym(st.code, j - 1), DOT, "{}: marker slot", case.name);
    }
    let mut out = Vec::new();
    expand2(layer, n, st, &mut out);
    let s_in = suffix_key(st, n, j);

    // The skip branch is always first and always leaves the code alone.
    let Some(Succ2::To(skip)) = out.first().copied() else {
        panic!("{}: no skip successor", case.name)
    };
    assert_eq!(skip.code, st.code, "{}: skip moved the code", case.name);
    assert_eq!(suffix_key(skip, n, j), s_in, "{}: skip moved S", case.name);

    match case.take {
        None => assert_eq!(out.len(), 1, "{}: take branch was not rejected", case.name),
        Some(want) => {
            assert_eq!(out.len(), 2, "{}: take branch missing", case.name);
            let Succ2::To(got) = out[1] else {
                panic!("{}: take completed a path", case.name)
            };
            assert_eq!(
                got.render(n, None),
                want,
                "{}: wrong take successor",
                case.name
            );
            let s_out = suffix_key(got, n, j);
            assert_eq!(
                (s_in ^ s_out) & !1,
                0,
                "{}: S moved outside bit g(j): {s_in:b} -> {s_out:b}",
                case.name
            );
            // Q2: the outgoing marker sits at `j`, that slot reads `.`, and so
            // it contributes g = 0 to the suffix key it now belongs to.
            if got.blocked {
                assert_eq!(sym(got.code, j), DOT, "{}: marker slot", case.name);
                assert_eq!(s_out & 1, 0, "{}: marker must give g(j) = 0", case.name);
            }
        }
    }
}

/// Claims A1, A2 and B1, exhaustively over every state of every layer.
///
/// The classification comes from [`phase_cut`], i.e. from the schedule itself
/// rather than from a restatement of it: whatever the cut calls phase A must
/// keep the suffix key inside the loaded pair, and whatever it calls phase B
/// must keep the prefix key fixed.
#[test]
fn every_layer_respects_its_phase_closure() {
    for n in 4..=9usize {
        let main = HalfTables::new(n, 1);
        let elided = HalfTables::new(n - 1, 1);
        let plan = layer_plan(n, Problem::Saw, Epilogue::Deferred);
        let rows = row_spans(&plan, n);
        for j in 1..n {
            for (r, span) in rows.iter().enumerate() {
                let row = &plan[span.clone()];
                let cut = phase_cut(row, j);
                for (k, layer) in row.iter().enumerate() {
                    let straddles = layer.op == Op2::Right { i: j - 1 };
                    let ix = Indexer::new(&main, &elided, layer.bp_in);
                    let mut buf = Vec::new();
                    ix.for_each(|_, st| {
                        let k_in = keys(st, n, j);
                        expand2(layer, n, st, &mut buf);
                        for s in &buf {
                            let Succ2::To(ns) = s else { continue };
                            let k_out = keys(*ns, n, j);
                            let where_ = format!(
                                "n {n}, j {j}, row {r}, layer {k} {:?}: {} -> {}",
                                layer.op,
                                st.render(n, layer.bp_in),
                                ns.render(n, layer.bp_out)
                            );
                            if k < cut {
                                // Phase A: the pair `S >> 1` is what must hold.
                                assert_eq!(
                                    k_in.s >> 1,
                                    k_out.s >> 1,
                                    "{where_}: left its suffix pair"
                                );
                                if !straddles {
                                    assert_eq!(k_in.s, k_out.s, "{where_}: moved S");
                                }
                            } else {
                                assert_eq!(k_in.p, k_out.p, "{where_}: moved P");
                            }
                        }
                    });
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Store isolation and conservation
// ---------------------------------------------------------------------------

/// A store holding every state of the width-`n` main space, with distinct
/// weights so that a lost or duplicated state cannot cancel out.
fn populated_store(n: usize, j: usize) -> Store<Mp61> {
    let mut store = Store::new(n, j, ());
    let main = HalfTables::new(n, 1);
    let elided = HalfTables::new(n - 1, 1);
    let ix = Indexer::new(&main, &elided, None);
    ix.for_each(|rank, st| store.seed(st, Mp61::new(rank + 1)));
    store
}

/// Loading a unit and storing it straight back is the identity on the store,
/// for both phases' unit shapes, and the units cover the population exactly.
///
/// This is the round-trip half of the conservation gate; the mass equalities
/// inside `load` and `store` are asserted on every unit of every run.
#[test]
fn load_store_round_trip_is_the_identity() {
    for n in 3..=8usize {
        for j in 1..n {
            let mut store = populated_store(n, j);
            let before = store.snapshot();
            let total = store.num_states();
            assert!(total > 0);

            let mut moved = 0usize;
            for pair in 0..1u32 << (n - j - 1) {
                let unit = store.load(Unit::SuffixPair { pair });
                moved += unit.len();
                store.store(unit);
            }
            assert_eq!(moved, total, "n {n}, j {j}: pairs must cover the store");
            assert_eq!(store.snapshot(), before, "n {n}, j {j}: pair round trip");

            let mut moved = 0usize;
            for key in 0..1u32 << j {
                let unit = store.load(Unit::Prefix { key });
                moved += unit.len();
                store.store(unit);
            }
            assert_eq!(moved, total, "n {n}, j {j}: prefixes must cover the store");
            assert_eq!(store.snapshot(), before, "n {n}, j {j}: prefix round trip");
        }
    }
}

/// The isolation check must be a *release* assert, not a debug one. This test
/// runs in both profiles and is the proof that the enforcement is live.
#[test]
#[should_panic(expected = "outside loaded unit")]
fn writing_a_foreign_state_panics() {
    let (n, j) = (8usize, 4usize);
    let mut store: Store<Mp61> = Store::new(n, j, ());
    let mut unit = store.load(Unit::SuffixPair { pair: 0 });
    // `)` at slot 5 has suffix key 0b0010, i.e. pair 1 — a foreign unit.
    let foreign = Compact::new(u64::from(CLOSE) << 10, false);
    assert_eq!(suffix_key(foreign, n, j) >> 1, 1);
    unit.add(foreign, &Mp61::one(()));
}

/// The negative control at driver scale: running the *whole schedule* with
/// v1's unpaired phase-A units must panic.
///
/// v1 loaded a single suffix bucket for phase A. `Right(j-1, j)` can flip
/// `g(j)`, walking a state out of it — the flaw pairing was introduced to fix.
/// If this returned, the isolation asserts would be decorative and every gate
/// in this file would be worthless.
#[test]
#[should_panic(expected = "outside loaded unit")]
fn the_v1_unpaired_schedule_escapes_its_bucket_mid_run() {
    engine_rs::run_split_unpaired::<Mp61>(6, 3, ());
}

/// The same flaw, isolated to one state and one layer.
#[test]
#[should_panic(expected = "outside loaded unit")]
fn a_single_suffix_bucket_is_not_closed_under_the_straddler() {
    let (n, j) = (8usize, 4usize);
    let layer = straddle_layer(n, j);
    let mut store: Store<Mp61> = Store::new(n, j, ());
    // `)`......., suffix key 0. The take branch of Right(3, 4) makes it
    // `)..()...`, whose suffix key is 1 — the neighbouring bucket.
    let st = Compact::new(code_of(")......."), false);
    assert_eq!(suffix_key(st, n, j), 0);
    store.seed(st, Mp61::one(()));
    let mut unit = store.load(Unit::Suffix { key: 0 });
    assert_eq!(unit.len(), 1);
    let mut buf = Vec::new();
    expand2(&layer, n, st, &mut buf);
    for s in &buf {
        if let Succ2::To(ns) = s {
            unit.add(*ns, &Mp61::one(()));
        }
    }
}

/// The same state and layer, but with the pair loaded: no panic, and the
/// successor lands inside the unit.
#[test]
fn the_suffix_pair_absorbs_the_straddler() {
    let (n, j) = (8usize, 4usize);
    let layer = straddle_layer(n, j);
    let mut store: Store<Mp61> = Store::new(n, j, ());
    let st = Compact::new(code_of(")......."), false);
    store.seed(st, Mp61::one(()));
    let mut unit = store.load(Unit::SuffixPair { pair: 0 });
    let mut buf = Vec::new();
    expand2(&layer, n, st, &mut buf);
    for s in &buf {
        if let Succ2::To(ns) = s {
            unit.add(*ns, &Mp61::one(()));
        }
    }
    assert_eq!(unit.len(), 2, "skip and take, both inside the pair");
    store.store(unit);
}

/// The same for a prefix bucket.
#[test]
#[should_panic(expected = "outside loaded unit")]
fn writing_outside_a_prefix_bucket_panics() {
    let (n, j) = (8usize, 4usize);
    let mut store: Store<Mp61> = Store::new(n, j, ());
    let mut unit = store.load(Unit::Prefix { key: 0 });
    let foreign = Compact::new(u64::from(CLOSE), false);
    assert_eq!(prefix_key(foreign, j), 1);
    unit.add(foreign, &Mp61::one(()));
}

/// Keys must come off the physical `n`-slot array, never off the elided
/// ranking string (review Q2). A blocked state's marker slot reads `.`, so its
/// physical key is that of the same code unblocked — while the elided code,
/// which the rank tables serialise, is a different string whose naive key
/// differs as soon as the marker sits left of `j`.
#[test]
fn keys_read_the_physical_array_not_the_elided_ranking() {
    let (n, j) = (8usize, 4usize);
    // `)` at 0, `(` at 2 matched at 5, marker at slot 1 (physically `.`).
    let code = code_of(").(..)..");
    let st = Compact::new(code, true);
    assert_eq!(sym(st.code, 1), DOT);
    assert_eq!(keys(st, n, j), keys(Compact::new(code, false), n, j));

    let elided = elide(code, 1);
    let naive_p = (0..j).fold(0u32, |k, i| k | (u32::from(sym(elided, i) != DOT) << i));
    assert_ne!(
        naive_p,
        prefix_key(st, j),
        "the elided string must not agree by accident, or this test proves nothing"
    );
}

// ---------------------------------------------------------------------------
// Unit sizing
// ---------------------------------------------------------------------------

/// Unit-size histogram, printed for the record.
///
/// The design sketch's §4 reads "bucket skew max/total is ~2.4x the uniform
/// share at every j", which its own `a(28)` table contradicts (there the
/// largest prefix bucket is 8.5x the uniform share at `j = 8` and 25x at
/// `j = 12`). 2.4 is instead the factor by which the largest bucket *shrinks*
/// per two columns of `j` — 46.3 / 19.7 = 19.7 / 8.4 = 2.35 in that table. The
/// third block below measures that factor directly, and gets 1.55 per column,
/// i.e. 2.40 per two: the sizing model holds, only its one-line summary is
/// garbled. So the assertion here is a smoke bound and the tables are the
/// point.
#[test]
fn unit_size_histogram() {
    fn header() {
        println!(
            "{:>3} {:>3} {:>3} {:>12} {:>6} {:>12} {:>7} {:>6} {:>12} {:>7} {:>6}",
            "N",
            "n",
            "j",
            "main states",
            "pairs",
            "max pair",
            "frac",
            "skew",
            "max prefix",
            "frac",
            "skew"
        );
    }
    fn row(n_cells: usize, j: usize) {
        let n = n_cells + 1;
        let u = unit_sizes(n, j);
        assert_eq!(u.pairs.len(), 1 << (n - j - 1));
        assert_eq!(u.prefixes.len(), 1 << j);
        println!(
            "{n_cells:>3} {n:>3} {j:>3} {:>12} {:>6} {:>12} {:>6.2}% {:>6.2} {:>12} {:>6.2}% {:>6.2}",
            u.total,
            u.pairs.len(),
            u.max_pair(),
            100.0 * u.max_pair() as f64 / u.total as f64,
            u.pair_skew(),
            u.max_prefix(),
            100.0 * u.max_prefix() as f64 / u.total as f64,
            u.prefix_skew(),
        );
        assert!(
            u.pair_skew() < 16.0 && u.prefix_skew() < 16.0,
            "N {n_cells}, j {j}: skew is not remotely mild"
        );
    }

    println!("\nsplit at j = n/2:");
    header();
    for n_cells in 11..=16usize {
        let n = n_cells + 1;
        row(n_cells, n / 2);
    }

    println!("\nsplit held at j = 6 while n grows:");
    header();
    for n_cells in 11..=16usize {
        row(n_cells, 6);
    }

    // The sketch's sizing model, stated as a rate: how fast the largest prefix
    // bucket shrinks per column of `j`, at fixed `n`.
    println!("\nlargest prefix bucket vs j, at N = 16 (n = 17):");
    println!(
        "{:>3} {:>12} {:>8} {:>10}",
        "j", "max prefix", "frac", "vs j-1"
    );
    let mut prev: Option<f64> = None;
    for j in 2..=12usize {
        let u = unit_sizes(17, j);
        let m = u.max_prefix() as f64;
        match prev {
            None => println!(
                "{j:>3} {:>12} {:>7.3}% {:>10}",
                u.max_prefix(),
                100.0 * m / u.total as f64,
                "-"
            ),
            Some(p) => {
                let r = p / m;
                println!(
                    "{j:>3} {:>12} {:>7.3}% {r:>10.3}",
                    u.max_prefix(),
                    100.0 * m / u.total as f64
                );
                // A band, not a constant: this is a model check ("the largest
                // bucket falls geometrically at roughly the sketch's rate"),
                // and 1.55 is an empirical value that a change of encoding
                // would legitimately move.
                assert!(
                    (1.4..1.7).contains(&r),
                    "j {j}: shrink rate {r:.3} left the sketch's ~1.55 per column"
                );
            }
        }
        prev = Some(m);
    }
}
