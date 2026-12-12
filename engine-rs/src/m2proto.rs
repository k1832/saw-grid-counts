//! In-RAM prototype of the M2 two-phase paired-bucket schedule.
//!
//! `notes/m2-design-sketch.md` §3b proposes running the out-of-core sweep as two
//! phases per grid row, so that no layer ever needs a state outside the unit
//! currently resident in RAM:
//!
//! - **Phase A** processes *pairs* of suffix buckets — keys differing only in
//!   the `g` bit of the split column `j` — through `Right(0,1) .. Down(j-2)`,
//!   then the straddling `Right(j-1,j)`, then `Down(j-1)`.
//! - **Phase B** processes single prefix buckets through
//!   `Right(j,j+1) .. Down(n-1)`.
//!
//! The schedule passed adversarial review on paper
//! (`notes/m2-bucketing-review2-gemini.md`). This module is the computational
//! check of that review: it holds the whole population in one [`Store`] and
//! makes the schedule reach it *only* through [`Store::load`] /
//! [`Store::store`], with `assert!` — not `debug_assert!` — on every state read
//! and written, keyed on the loaded unit's `P`/`S` membership. If the schedule
//! secretly needs a foreign state, the assert fires; it cannot degrade into a
//! quietly wrong answer.
//!
//! Clarity over speed: there is no disk, no rank tables, no packing, and the
//! store is a `BTreeMap` per `(P, S)` chunk. What it validates is the
//! *schedule*; the transitions come from [`crate::engine2::expand2`] unchanged.
//!
//! # Layer order
//!
//! The global order interleaves `Right` and `Down`, so "phase A" and "phase B"
//! are not two independent halves of a row — they are a *cut* of one sequence.
//! [`phase_cut`] places the cut at the first layer whose active columns all lie
//! at or past `j` (that is `Right(j, j+1)`) and then asserts that every layer
//! before it writes at most as far as `j` and every layer after it writes no
//! lower. Each unit runs the whole phase-A subsequence in order before any unit
//! starts phase B, so the per-state layer order is exactly the global one.

use std::collections::BTreeMap;
use std::ops::Range;

use crate::engine2::{Epilogue, Layer, Op2, Problem, Succ2, expand2, layer_plan};
use crate::rank::HalfTables;
use crate::state2::{CLOSE, Compact, DOT, sym};
use crate::weight::Weight;

// ---------------------------------------------------------------------------
// Bucket keys
// ---------------------------------------------------------------------------

/// `g` bits of slots `[lo, hi)`, low bit first, read off the **physical**
/// `n`-length slot array.
///
/// The review's binding requirement (Q2): a blocked state's marker slot holds
/// `.` in `Compact::code` — the elision to width `n - 1` happens only inside
/// [`crate::rank`], as a serialisation of the payload — so reading `code`
/// directly is exactly "the physical array with the marker restored as `.`",
/// and the marker crossing column `j` cannot shift a key boundary.
fn g_bits(code: u64, lo: usize, hi: usize) -> u32 {
    debug_assert!(hi - lo <= 32, "key wider than u32");
    let mut key = 0u32;
    for (b, i) in (lo..hi).enumerate() {
        key |= u32::from(sym(code, i) != DOT) << b;
    }
    key
}

/// `P(s)`: `g` bits of slots `[0, j)`.
pub fn prefix_key(st: Compact, j: usize) -> u32 {
    g_bits(st.code, 0, j)
}

/// `S(s)`: `g` bits of slots `[j, n)`, with bit 0 = `g(j)`.
pub fn suffix_key(st: Compact, n: usize, j: usize) -> u32 {
    g_bits(st.code, j, n)
}

/// Both bucket keys of a state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keys {
    pub p: u32,
    pub s: u32,
}

pub fn keys(st: Compact, n: usize, j: usize) -> Keys {
    Keys {
        p: prefix_key(st, j),
        s: suffix_key(st, n, j),
    }
}

/// The RAM-resident unit of one phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    /// Phase A: suffix keys `2 * pair` and `2 * pair + 1`, i.e. the two keys
    /// that agree everywhere but in bit `g(j)` — the one bit the straddling
    /// `Right(j-1, j)` can move.
    SuffixPair { pair: u32 },
    /// Phase B: one prefix key.
    Prefix { key: u32 },
    /// One suffix key on its own — the **v1** phase-A unit, which the schedule
    /// never uses.
    ///
    /// Kept so the negative control is expressible: v1 died because
    /// `Right(j-1, j)` can flip `g(j)` and walk a state out of a single suffix
    /// bucket. Loading one of these and running the straddler must trip the
    /// isolation assert, which is what says the assert has teeth and that
    /// pairing is what fixes v1 rather than the harness being lenient.
    Suffix { key: u32 },
}

impl Unit {
    pub fn contains(self, k: Keys) -> bool {
        match self {
            Unit::SuffixPair { pair } => k.s >> 1 == pair,
            Unit::Prefix { key } => k.p == key,
            Unit::Suffix { key } => k.s == key,
        }
    }
}

// ---------------------------------------------------------------------------
// The store and its units
// ---------------------------------------------------------------------------

/// The whole state population, laid out as one map per `(P, S)` chunk.
///
/// This stands in for the fixed hybrid disk layout of the design sketch: a
/// prefix bucket is the run of chunks sharing `P`, a suffix bucket the run
/// sharing `S`. Processing may only reach it through [`Store::load`] and
/// [`Store::store`]; [`Store::snapshot`] is inspection (the row-boundary
/// comparison and the final answer read-out), not processing.
pub struct Store<W: Weight> {
    n: usize,
    j: usize,
    ctx: W::Ctx,
    chunks: Vec<BTreeMap<Compact, W>>,
}

impl<W: Weight> Store<W> {
    pub fn new(n: usize, j: usize, ctx: W::Ctx) -> Self {
        assert!(j >= 1 && j < n, "split column {j} outside 1 .. {n}");
        // One map per chunk is only affordable while `2^n` is small; the
        // prototype never runs past the bit-identity gate's `N = 11`.
        assert!(n <= 20, "the prototype materialises 2^n chunk maps");
        Store {
            n,
            j,
            ctx,
            chunks: (0..1usize << n).map(|_| BTreeMap::new()).collect(),
        }
    }

    fn slot(&self, k: Keys) -> usize {
        ((k.p as usize) << (self.n - self.j)) | k.s as usize
    }

    /// Places the sweep's initial state. Panics if the state is already there.
    pub fn seed(&mut self, st: Compact, w: W) {
        let slot = self.slot(keys(st, self.n, self.j));
        assert!(
            self.chunks[slot].insert(st, w).is_none(),
            "seeded a state twice"
        );
    }

    /// Every state with a non-zero weight, in state order.
    pub fn snapshot(&self) -> BTreeMap<Compact, W> {
        let zero = W::default();
        self.chunks
            .iter()
            .flat_map(|c| c.iter())
            .filter(|(_, w)| **w != zero)
            .map(|(st, w)| (*st, w.clone()))
            .collect()
    }

    pub fn num_states(&self) -> usize {
        self.chunks.iter().map(BTreeMap::len).sum()
    }

    /// Removes `unit`'s chunks from the store and hands them over as one
    /// working set.
    ///
    /// Asserts that the merge loses nothing: no two chunks of a unit can hold
    /// the same state (the chunk is a function of the state), and the mass in
    /// the chunks equals the mass handed over.
    ///
    /// The `drained` total is summed in a pass of its own, *before* the chunks
    /// are emptied. Accumulating it inside the drain loop instead would make
    /// the comparison tautological — a state dropped on the way into `states`
    /// would be missing from both sides.
    pub fn load(&mut self, unit: Unit) -> Loaded<W> {
        let (n, j, ctx) = (self.n, self.j, self.ctx);
        let slots = self.slots_of(unit);
        let mut drained = W::default();
        for &slot in &slots {
            for w in self.chunks[slot].values() {
                drained.add_assign(w, ctx);
            }
        }

        let mut states: BTreeMap<Compact, W> = BTreeMap::new();
        for slot in slots {
            for (st, w) in std::mem::take(&mut self.chunks[slot]) {
                assert!(
                    unit.contains(keys(st, n, j)),
                    "chunk {slot} holds state {} outside loaded unit {unit:?}",
                    st.render(n, None)
                );
                assert!(
                    states.insert(st, w).is_none(),
                    "two chunks of one unit held the same state"
                );
            }
        }
        let held = mass(states.values(), ctx);
        assert!(held == drained, "load lost or duplicated weight");
        Loaded {
            unit,
            n,
            j,
            ctx,
            states,
        }
    }

    /// Returns a working set to the store, re-deriving each state's chunk.
    ///
    /// Phase A rewrites prefix keys and phase B rewrites suffix keys, so states
    /// do move between chunks; what they may never do is leave the unit, which
    /// is asserted per state. The destination chunks were emptied by
    /// [`Store::load`], so every insert must be into a free slot — that is the
    /// disjointness of pair write-backs (review Q3) made mechanical.
    ///
    /// As in [`Store::load`], the two masses come from independent traversals —
    /// the unit's map before the writes, the destination chunks after them — so
    /// a state that failed to land is a failure rather than a matched pair of
    /// omissions.
    pub fn store(&mut self, unit: Loaded<W>) {
        assert_eq!(unit.n, self.n);
        assert_eq!(unit.j, self.j);
        let held = mass(unit.states.values(), self.ctx);
        let mut touched: Vec<usize> = Vec::new();
        for (st, w) in unit.states {
            let k = keys(st, self.n, self.j);
            assert!(
                unit.unit.contains(k),
                "state {} escaped its unit {:?}",
                st.render(self.n, None),
                unit.unit
            );
            let slot = self.slot(k);
            assert!(
                self.chunks[slot].insert(st, w).is_none(),
                "write-back collided in chunk {slot}: units are not disjoint"
            );
            touched.push(slot);
        }
        touched.sort_unstable();
        touched.dedup();
        let mut written = W::default();
        for slot in touched {
            for w in self.chunks[slot].values() {
                written.add_assign(w, self.ctx);
            }
        }
        assert!(held == written, "store lost or duplicated weight");
    }

    /// Chunk indices a unit owns.
    fn slots_of(&self, unit: Unit) -> Vec<usize> {
        let (np, ns) = (1usize << self.j, 1usize << (self.n - self.j));
        match unit {
            Unit::SuffixPair { pair } => {
                let s0 = 2 * pair as usize;
                assert!(s0 + 1 < ns, "suffix pair {pair} out of range");
                (0..np)
                    .flat_map(|p| [p * ns + s0, p * ns + s0 + 1])
                    .collect()
            }
            Unit::Prefix { key } => {
                let p = key as usize;
                assert!(p < np, "prefix key {key} out of range");
                (0..ns).map(|s| p * ns + s).collect()
            }
            Unit::Suffix { key } => {
                let s = key as usize;
                assert!(s < ns, "suffix key {key} out of range");
                (0..np).map(|p| p * ns + s).collect()
            }
        }
    }
}

/// One unit's states, resident in RAM.
///
/// Every read and every write goes through [`Loaded::add`] or the drain in
/// [`run_layer`], both of which assert unit membership in release builds.
pub struct Loaded<W: Weight> {
    unit: Unit,
    n: usize,
    j: usize,
    ctx: W::Ctx,
    states: BTreeMap<Compact, W>,
}

impl<W: Weight> Loaded<W> {
    pub fn unit(&self) -> Unit {
        self.unit
    }

    pub fn len(&self) -> usize {
        self.states.len()
    }

    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    /// Total weight held, i.e. what a load/store round trip must preserve.
    pub fn mass(&self) -> W {
        mass(self.states.values(), self.ctx)
    }

    /// Adds `w` to `st`, refusing any state outside the loaded unit.
    ///
    /// This is the isolation gate the whole prototype exists for, so the check
    /// is an `assert!`: it holds in release builds too.
    pub fn add(&mut self, st: Compact, w: &W) {
        let k = keys(st, self.n, self.j);
        assert!(
            self.unit.contains(k),
            "write to state {} (P {}, S {}) outside loaded unit {:?}",
            st.render(self.n, None),
            k.p,
            k.s,
            self.unit
        );
        self.states.entry(st).or_default().add_assign(w, self.ctx);
    }
}

fn mass<'a, W: Weight + 'a>(it: impl Iterator<Item = &'a W>, ctx: W::Ctx) -> W {
    let mut m = W::default();
    for w in it {
        m.add_assign(w, ctx);
    }
    m
}

// ---------------------------------------------------------------------------
// The schedule
// ---------------------------------------------------------------------------

/// Columns a layer's transitions may write, other than a `g`-invariant far-end
/// flip.
fn active(op: Op2) -> (usize, usize) {
    match op {
        Op2::Right { i } => (i, i + 1),
        Op2::Down { c, .. } | Op2::Leave { c } => (c, c),
    }
}

/// Where one grid row's layer sequence splits into phase A and phase B.
///
/// The cut is the first layer whose active columns all lie at or past `j` —
/// `Right(j, j+1)`, since `Down(j-1)` still writes `j - 1`. The two loops after
/// it are the check that the interleaved order really does cut cleanly: no
/// phase-A layer may write past `j` (it may write *to* `j`: that is the
/// straddler, which is why phase-A units are suffix *pairs*), and no phase-B
/// layer may write below it.
pub fn phase_cut(row: &[Layer], j: usize) -> usize {
    let cut = row
        .iter()
        .position(|l| active(l.op).0 >= j)
        .unwrap_or(row.len());
    for (k, l) in row.iter().enumerate() {
        let (lo, hi) = active(l.op);
        if k < cut {
            assert!(
                hi <= j,
                "phase-A layer {k} {:?} writes past column {j}",
                l.op
            );
        } else {
            assert!(
                lo >= j,
                "phase-B layer {k} {:?} writes below column {j}",
                l.op
            );
        }
    }
    cut
}

/// Layer index ranges of the `n` grid rows, one `Right(0,1)` each.
pub fn row_spans(plan: &[Layer], n: usize) -> Vec<Range<usize>> {
    let starts: Vec<usize> = plan
        .iter()
        .enumerate()
        .filter(|(_, l)| matches!(l.op, Op2::Right { i: 0 }))
        .map(|(k, _)| k)
        .collect();
    assert_eq!(starts.len(), n, "expected one Right(0,1) per grid row");
    assert_eq!(starts[0], 0, "the plan must open a row");
    (0..n)
        .map(|r| starts[r]..starts.get(r + 1).copied().unwrap_or(plan.len()))
        .collect()
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ProtoStats {
    /// Largest phase-A unit, in states held at load time.
    pub max_pair_states: usize,
    /// Largest phase-B unit, in states held at load time.
    pub max_prefix_states: usize,
    pub units_loaded: usize,
    /// Successor edges emitted, comparable with [`crate::Stats2::transitions`].
    pub transitions: u64,
}

pub struct ProtoResult<W> {
    /// `a(N)`, read the same way [`crate::sweep2`] reads it under
    /// [`Epilogue::Deferred`]: the weight of the single final state.
    pub acc: W,
    /// Weight absorbed by `Succ2::Complete` during the sweep. Expected to stay
    /// zero under `Deferred`, where `h0 = 1` forbids two terminal-linked
    /// fragments from ever meeting; recorded rather than assumed.
    pub complete_acc: W,
    pub stats: ProtoStats,
}

/// Runs one layer over a loaded unit, in place.
fn run_layer<W: Weight>(
    unit: &mut Loaded<W>,
    layer: &Layer,
    n: usize,
    stats: &mut ProtoStats,
) -> W {
    let ctx = unit.ctx;
    let zero = W::default();
    let mut acc = W::default();
    let mut buf: Vec<Succ2> = Vec::with_capacity(2);
    // Draining first makes the pass a genuine layer step rather than an
    // in-place edit, and it is what forces every successor back through the
    // membership check in `Loaded::add`.
    let inputs = std::mem::take(&mut unit.states);
    for (st, w) in inputs {
        if w == zero {
            continue;
        }
        assert!(
            unit.unit.contains(keys(st, n, unit.j)),
            "read of state {} outside loaded unit {:?}",
            st.render(n, None),
            unit.unit
        );
        expand2(layer, n, st, &mut buf);
        stats.transitions += buf.len() as u64;
        for s in buf.iter() {
            match s {
                Succ2::Complete => acc.add_assign(&w, ctx),
                Succ2::To(ns) => unit.add(*ns, &w),
            }
        }
    }
    acc
}

/// What shape of unit phase A loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhaseA {
    /// v2, the schedule under test: suffix buckets in pairs.
    Paired,
    /// v1, kept only as the driver-level negative control: one suffix bucket at
    /// a time. Not closed under `Right(j-1, j)`, so a real run must trip the
    /// isolation assert.
    Unpaired,
}

/// The two-phase schedule at split column `j`, calling `on_row(r, population)`
/// after each grid row's phase B.
pub fn run_split_with_hook<W: Weight>(
    n_cells: usize,
    j: usize,
    ctx: W::Ctx,
    on_row: impl FnMut(usize, &BTreeMap<Compact, W>),
) -> ProtoResult<W> {
    run_split_core(n_cells, j, ctx, PhaseA::Paired, on_row)
}

/// The schedule with v1's unpaired phase-A units, which must panic.
///
/// This is the negative control at driver scale: if it ever *returned*, the
/// isolation asserts would be decorative and every gate resting on them would
/// be worthless. See [`PhaseA::Unpaired`].
pub fn run_split_unpaired<W: Weight>(n_cells: usize, j: usize, ctx: W::Ctx) -> ProtoResult<W> {
    run_split_core(n_cells, j, ctx, PhaseA::Unpaired, |_, _| {})
}

fn run_split_core<W: Weight>(
    n_cells: usize,
    j: usize,
    ctx: W::Ctx,
    phase_a: PhaseA,
    mut on_row: impl FnMut(usize, &BTreeMap<Compact, W>),
) -> ProtoResult<W> {
    if n_cells == 0 {
        return ProtoResult {
            acc: W::default(),
            complete_acc: W::default(),
            stats: ProtoStats::default(),
        };
    }
    let n = n_cells + 1;
    let plan = layer_plan(n, Problem::Saw, Epilogue::Deferred);
    let rows = row_spans(&plan, n);

    let mut store = Store::new(n, j, ctx);
    store.seed(Compact::new(u64::from(CLOSE), false), W::one(ctx));

    let mut complete_acc = W::default();
    let mut stats = ProtoStats::default();
    let mut acc = W::default();

    for (r, span) in rows.iter().enumerate() {
        let row = &plan[span.clone()];
        let cut = phase_cut(row, j);

        let a_units: Vec<Unit> = match phase_a {
            PhaseA::Paired => (0..1u32 << (n - j - 1))
                .map(|pair| Unit::SuffixPair { pair })
                .collect(),
            PhaseA::Unpaired => (0..1u32 << (n - j))
                .map(|key| Unit::Suffix { key })
                .collect(),
        };
        for u in a_units {
            let mut unit = store.load(u);
            stats.units_loaded += 1;
            stats.max_pair_states = stats.max_pair_states.max(unit.len());
            for layer in &row[..cut] {
                let a = run_layer(&mut unit, layer, n, &mut stats);
                complete_acc.add_assign(&a, ctx);
            }
            store.store(unit);
        }

        for key in 0..1u32 << j {
            let mut unit = store.load(Unit::Prefix { key });
            stats.units_loaded += 1;
            stats.max_prefix_states = stats.max_prefix_states.max(unit.len());
            for layer in &row[cut..] {
                let a = run_layer(&mut unit, layer, n, &mut stats);
                complete_acc.add_assign(&a, ctx);
            }
            store.store(unit);
        }

        let snap = store.snapshot();
        if r + 1 == rows.len() {
            let target = Compact::new(u64::from(CLOSE) << (2 * (n - 1)), false);
            acc = snap.get(&target).cloned().unwrap_or_default();
        }
        on_row(r, &snap);
    }

    ProtoResult {
        acc,
        complete_acc,
        stats,
    }
}

/// [`run_split_with_hook`] without the per-row hook.
pub fn run_split<W: Weight>(n_cells: usize, j: usize, ctx: W::Ctx) -> ProtoResult<W> {
    run_split_with_hook(n_cells, j, ctx, |_, _: &BTreeMap<Compact, W>| {})
}

// ---------------------------------------------------------------------------
// Unit sizing
// ---------------------------------------------------------------------------

/// Slot counts per unit for the width-`n` **main** state space (`h0 = 1`,
/// no blocked block), which is the array the design sketch's transfer-matrix
/// numbers size.
pub struct UnitSizes {
    pub n: usize,
    pub j: usize,
    pub total: u64,
    /// Phase-A units, indexed by `S >> 1`.
    pub pairs: Vec<u64>,
    /// Phase-B units, indexed by `P`.
    pub prefixes: Vec<u64>,
}

impl UnitSizes {
    pub fn max_pair(&self) -> u64 {
        self.pairs.iter().copied().max().unwrap_or(0)
    }

    pub fn max_prefix(&self) -> u64 {
        self.prefixes.iter().copied().max().unwrap_or(0)
    }

    /// Largest unit as a multiple of the share it would hold if every unit were
    /// equal — the "skew" the sketch quotes as ~2.4x.
    pub fn pair_skew(&self) -> f64 {
        self.max_pair() as f64 * self.pairs.len() as f64 / self.total as f64
    }

    pub fn prefix_skew(&self) -> f64 {
        self.max_prefix() as f64 * self.prefixes.len() as f64 / self.total as f64
    }
}

pub fn unit_sizes(n: usize, j: usize) -> UnitSizes {
    assert!(j >= 1 && j < n, "split column {j} outside 1 .. {n}");
    let t = HalfTables::new(n, 1);
    let mut pairs = vec![0u64; 1usize << (n - j - 1)];
    let mut prefixes = vec![0u64; 1usize << j];
    t.for_each(|_, code| {
        pairs[(g_bits(code, j, n) >> 1) as usize] += 1;
        prefixes[g_bits(code, 0, j) as usize] += 1;
    });
    let total = t.total();
    assert_eq!(
        pairs.iter().sum::<u64>(),
        total,
        "pairs must tile the space"
    );
    assert_eq!(
        prefixes.iter().sum::<u64>(),
        total,
        "prefix buckets must tile the space"
    );
    UnitSizes {
        n,
        j,
        total,
        pairs,
        prefixes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::weight::Mp61;

    /// The cut lands exactly where §3b puts it: after `Down(j-1)` in an
    /// ordinary row, after `Right(j-1,j)` in the deferred last row.
    #[test]
    fn phase_cut_matches_the_spec() {
        for n in 4..=10usize {
            let plan = layer_plan(n, Problem::Saw, Epilogue::Deferred);
            let rows = row_spans(&plan, n);
            for j in 1..n {
                for (r, span) in rows.iter().enumerate() {
                    let row = &plan[span.clone()];
                    let cut = phase_cut(row, j);
                    assert_eq!(
                        row[cut - 1].op,
                        if r + 1 == n {
                            Op2::Right { i: j - 1 }
                        } else {
                            Op2::Down {
                                c: j - 1,
                                term: false,
                            }
                        },
                        "n {n}, row {r}, j {j}: phase A ends at the wrong layer"
                    );
                    // Phase B opens on `Right(j, j+1)` whenever that layer
                    // exists; at `j = n - 1` it opens on `Down(n-1)` instead,
                    // and the deferred last row has no phase B at all.
                    if cut < row.len() {
                        assert_eq!(
                            row[cut].op,
                            if j + 1 < n {
                                Op2::Right { i: j }
                            } else {
                                Op2::Down { c: j, term: false }
                            },
                            "n {n}, row {r}, j {j}: phase B starts at the wrong layer"
                        );
                    }
                }
            }
        }
    }

    /// Chunk indices are a partition: every unit of a phase owns a disjoint set
    /// of chunks, and the two phases each cover all of them.
    #[test]
    fn units_partition_the_chunks() {
        for n in 3..=9usize {
            for j in 1..n {
                let store: Store<Mp61> = Store::new(n, j, ());
                let mut seen = vec![0usize; 1usize << n];
                for pair in 0..1u32 << (n - j - 1) {
                    for s in store.slots_of(Unit::SuffixPair { pair }) {
                        seen[s] += 1;
                    }
                }
                assert!(seen.iter().all(|&c| c == 1), "pairs, n {n}, j {j}");
                let mut seen = vec![0usize; 1usize << n];
                for key in 0..1u32 << j {
                    for s in store.slots_of(Unit::Prefix { key }) {
                        seen[s] += 1;
                    }
                }
                assert!(seen.iter().all(|&c| c == 1), "prefixes, n {n}, j {j}");
            }
        }
    }
}
