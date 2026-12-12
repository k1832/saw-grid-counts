//! Stage M0b frontier sweep on compact codes, indexed by rank into a flat array.
//!
//! The edge order is identical to [`crate::engine`]: for each row, for each
//! column, branch on the right edge and then take the forced down edge (or, in
//! the last row, retire the vertex). What changes is the state representation
//! and the store: mate codes become the 2-bit nested code of [`crate::state2`],
//! and the hash map becomes a flat `Vec<W>` addressed by the minimal perfect
//! hash of [`crate::rank`].
//!
//! # Why the layer plan carries `bp`, `h0` and `t`
//!
//! *`bp`* — the blocked-candidate slot. Just before the right edge at columns
//! `(c, c+1)`, only slot `c` can already have degree 2, because slots left of
//! `c` hold row `r+1` vertices and slots right of `c` have seen at most their
//! own down edge. So one flag plus a per-layer position replaces Iwashita's
//! `*` symbol. After the right edge the marker moves to slot `c+1`, which is
//! why the family is column-aligned rather than global.
//!
//! *`h0`* — the number of unmatched `)`, i.e. of terminal-linked fragments.
//!
//! *`t`* — the far terminal `v(n-1, n-1)` occupies slot `n-1` for the whole of
//! the last row, and the slot's blocked-ness is read off the code rather than
//! off `bp`. See [`Epilogue`] for the two ways of doing that.

use std::sync::Mutex;

use rayon::prelude::*;

use crate::motzkin;
use crate::rank::{HalfTables, Indexer};
use crate::state2::{CLOSE, Compact, DOT, FarEnd, OPEN, far_end, sym, with_sym};
use crate::weight::Weight;

/// Which structure the sweep counts.
///
/// All three share this module's frontier machinery and differ in two rules of
/// [`expand2_into`] plus the code family the plan runs in: the Hamiltonian
/// problems leave no vertex at degree 0, and the cycle problem has no terminals
/// at all, so its codes start at height 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// Corner-to-corner self-avoiding paths, OEIS A007764: `s` and `t` have
    /// degree 1, every other vertex degree 0 or 2.
    Saw,
    /// Corner-to-corner Hamiltonian paths: [`Problem::Saw`] with degree 0
    /// forbidden.
    ///
    /// Ground truth is the *even* half of OEIS A121788 (`lit/b121788.txt`,
    /// indexed by cells per side). A121788 counts corner-to-corner paths of
    /// **maximum** length, which are Hamiltonian only when the number of
    /// vertices per side is odd, i.e. at even `N`; at odd `N` a Hamiltonian
    /// corner-to-corner path cannot exist (both corners take the same colour of
    /// the bipartition while the grid has an even number of vertices) and this
    /// problem counts 0 where A121788 lists a larger number.
    HamPath,
    /// Hamiltonian cycles on the `n x n` vertex grid, OEIS A003763 at `n = 2k`:
    /// every vertex has degree 2 and the whole grid is a single cycle. Zero for
    /// an odd number of vertices per side, again by the bipartition.
    HamCycle,
}

impl Problem {
    /// Unmatched `)` the codes of this problem start with, i.e. the number of
    /// terminal-linked fragments: one for `s` in the path problems, none in the
    /// cycle problem, which has no terminals.
    pub fn h0(self) -> usize {
        match self {
            Problem::Saw | Problem::HamPath => 1,
            Problem::HamCycle => 0,
        }
    }

    /// Whether a vertex may be left unvisited. False is what makes a problem
    /// Hamiltonian, and it is the only thing the hot loop asks.
    #[inline]
    fn allows_degree_zero(self) -> bool {
        matches!(self, Problem::Saw)
    }

    /// The command-line and manifest spelling.
    pub fn tag(self) -> &'static str {
        match self {
            Problem::Saw => "saw",
            Problem::HamPath => "hampath",
            Problem::HamCycle => "hamcycle",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "saw" => Some(Problem::Saw),
            "hampath" => Some(Problem::HamPath),
            "hamcycle" => Some(Problem::HamCycle),
            _ => None,
        }
    }
}

/// How the last row treats the far terminal `t = v(n-1, n-1)`.
///
/// The two modes are genuinely different dynamic programs, not two encodings of
/// one: the faithful one kills or absorbs a state the moment the two
/// terminal-linked fragments meet, the deferred one keeps it and reads the
/// answer off a single final state. They agree on `a(N)`, which is what the
/// tests check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Epilogue {
    /// Mirror `engine.py` statement for statement: `t` enters the frontier as a
    /// degree-0 terminal, so from that moment two terminal-linked fragments
    /// coexist and the family jumps to `h0 = 2`. Required by the layer-by-layer
    /// differential gate — and it costs memory, because the `h0 = 2` family is
    /// larger than the `h0 = 1` one (1.32x at `n = 28`, tending to 1.5x).
    Faithful,
    /// Treat `t` as an ordinary vertex capped at degree 1: its down edge follows
    /// the ordinary forced rule, a second edge into it is rejected, and the
    /// answer is the weight of the single final state "s-fragment ends at `t`,
    /// nothing else dangling". The whole sweep stays in the `h0 = 1` family, so
    /// the count array is exactly `M_{n+1} - M_{n-1}` (TR eq. 4). The last row
    /// needs no `Leave` layers either, since a state with anything still
    /// dangling simply is not the final state.
    Deferred,
}

/// What slot `n - 1` holds, and hence how a `.` there reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TSlot {
    /// An ordinary frontier vertex; `t` has not been reached yet.
    Absent,
    /// `t` as a closed terminal ([`Epilogue::Faithful`]): `.` means it has
    /// already spent its single edge.
    Closed,
    /// `t` as an ordinary degree-capped vertex ([`Epilogue::Deferred`]):
    /// anything but `.` means it has already spent its single edge.
    Open,
}

/// One edge decision at one position, in the M0a sweep order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op2 {
    /// Horizontal edge between slots `i` and `i + 1`.
    Right { i: usize },
    /// Forced vertical edge below slot `c`; `term` marks the new vertex as the
    /// closed terminal `t`.
    Down { c: usize, term: bool },
    /// Last-row vertex leaves the frontier.
    Leave { c: usize },
}

/// A sweep layer together with the state families on either side of it.
#[derive(Clone, Copy, Debug)]
pub struct Layer {
    pub op: Op2,
    pub problem: Problem,
    pub bp_in: Option<usize>,
    pub bp_out: Option<usize>,
    pub h0_in: usize,
    pub h0_out: usize,
    pub t_in: TSlot,
    pub t_out: TSlot,
}

/// The layer schedule for an `n x n` vertex grid (`n = N + 1` cells per side).
pub fn layer_plan(n: usize, problem: Problem, mode: Epilogue) -> Vec<Layer> {
    assert!(n >= 2, "grid needs at least 2 vertices per side");
    assert!(
        problem == Problem::Saw || mode == Epilogue::Deferred,
        "{problem:?} is implemented for the deferred epilogue only"
    );
    let mut plan = Vec::with_capacity(2 * n * n);
    let mut bp: Option<usize> = None;
    let mut h0 = problem.h0();
    let mut t = TSlot::Absent;
    for r in 0..n {
        let last_row = r + 1 == n;
        for c in 0..n {
            if c + 1 < n {
                // In the last row slot n-1 holds `t`, whose blocked-ness is read
                // off the code itself, so the marker never lands there.
                let bp_out = if last_row && c + 1 > n - 2 {
                    None
                } else {
                    Some(c + 1)
                };
                plan.push(Layer {
                    op: Op2::Right { i: c },
                    problem,
                    bp_in: bp,
                    bp_out,
                    h0_in: h0,
                    h0_out: h0,
                    t_in: t,
                    t_out: t,
                });
                bp = bp_out;
            }
            if last_row {
                if mode == Epilogue::Faithful {
                    plan.push(Layer {
                        op: Op2::Leave { c },
                        problem,
                        bp_in: bp,
                        bp_out: bp,
                        h0_in: h0,
                        h0_out: h0,
                        t_in: t,
                        t_out: t,
                    });
                }
            } else {
                // The cycle problem has no terminals, so no down edge ever
                // reaches one and `t` stays `Absent` for the whole sweep.
                let reaches_t = r + 2 == n && c + 1 == n && problem != Problem::HamCycle;
                let term = reaches_t && mode == Epilogue::Faithful;
                let bp_out = if c + 1 < n { bp } else { None };
                let h0_out = if term { 2 } else { h0 };
                let t_out = if reaches_t {
                    match mode {
                        Epilogue::Faithful => TSlot::Closed,
                        Epilogue::Deferred => TSlot::Open,
                    }
                } else {
                    t
                };
                plan.push(Layer {
                    op: Op2::Down { c, term },
                    problem,
                    bp_in: bp,
                    bp_out,
                    h0_in: h0,
                    h0_out,
                    t_in: t,
                    t_out,
                });
                bp = bp_out;
                h0 = h0_out;
                t = t_out;
            }
        }
    }
    plan
}

/// Rank tables for every family the sweep visits: widths `n` and `n - 1`, at
/// the problem's own start height and — under [`Epilogue::Faithful`] — at 2.
pub struct Tables {
    pub n: usize,
    /// The start height every layer of a [`Epilogue::Deferred`] plan runs at:
    /// 1 for the path problems, 0 for the cycle problem.
    h0: usize,
    base: (HalfTables, HalfTables),
    two: Option<(HalfTables, HalfTables)>,
}

impl Tables {
    /// Only [`Epilogue::Faithful`] ever reaches `h0 = 2`, and those tables are
    /// the same size as the `h0 = 1` pair, so building them unconditionally
    /// would double table memory and build time for nothing.
    pub fn new(n: usize, problem: Problem, mode: Epilogue) -> Self {
        let h0 = problem.h0();
        Tables {
            n,
            h0,
            base: (HalfTables::new(n, h0), HalfTables::new(n - 1, h0)),
            two: (mode == Epilogue::Faithful)
                .then(|| (HalfTables::new(n, 2), HalfTables::new(n - 1, 2))),
        }
    }

    pub fn indexer(&self, h0: usize, bp: Option<usize>) -> Indexer<'_> {
        let (main, elided) = if h0 == self.h0 {
            &self.base
        } else {
            self.two
                .as_ref()
                .expect("this epilogue never reaches two terminal-linked fragments")
        };
        Indexer::new(main, elided, bp)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats2 {
    /// Largest number of non-zero weights held between layers.
    pub peak_states: usize,
    /// Largest count array allocated.
    pub peak_slots: usize,
    /// Successor edges emitted across the whole sweep.
    pub transitions: u64,
    /// Slots of scratch the in-place sweep held at once, summed over threads.
    ///
    /// Zero for the double-buffered sweep, which has no scratch. Each buffer
    /// only ever grows and is reused across groups and layers, so the total at
    /// the end of the sweep *is* the peak — this is the memory the in-place
    /// mode pays instead of a second array.
    pub peak_scratch_slots: usize,
}

pub struct Sweep2Result<W> {
    pub acc: W,
    pub stats: Stats2,
}

/// What one edge decision does to one state.
///
/// Public because the M2 prototype ([`crate::m2proto`]) is a second driver over
/// the same transitions: its point is that only the *schedule* is new.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Succ2 {
    Complete,
    To(Compact),
}

/// Most successors a state can have: a `Right` layer branches into skip and
/// take, every other op is deterministic.
pub const MAX_SUCC: usize = 2;

/// Successors of `st` under `layer`, written into `out`.
///
/// Kept as the `Vec` form because [`crate::m2proto`] and the tests read it that
/// way; the sweeps call [`expand2_into`], which is the same code over a
/// fixed-size buffer the compiler can keep in registers.
pub fn expand2(layer: &Layer, n: usize, st: Compact, out: &mut Vec<Succ2>) {
    let mut buf = [Succ2::Complete; MAX_SUCC];
    let k = expand2_into(layer, n, st, &mut buf);
    out.clear();
    out.extend_from_slice(&buf[..k]);
}

/// Successors of `st` under `layer` into a fixed buffer; returns how many.
///
/// The hot loops call this rather than the `Vec` form: a `Vec` push is a
/// capacity check, a store and a length update through memory on a path where
/// the whole result is two words. Measured at 5-7% of the in-RAM sweep.
#[inline]
pub fn expand2_into(layer: &Layer, n: usize, st: Compact, out: &mut [Succ2; MAX_SUCC]) -> usize {
    let mut k = 0usize;
    // `out` is threaded through rather than captured: a closure that borrowed
    // it for the whole body would force the buffer into memory, and the point
    // of the fixed size is that it stays in registers.
    let push = |s: Succ2, k: &mut usize, out: &mut [Succ2; MAX_SUCC]| {
        out[*k] = s;
        *k += 1;
    };
    match layer.op {
        Op2::Right { i } => {
            let j = i + 1;
            debug_assert!(layer.bp_in.is_none() || layer.bp_in == Some(i));
            // Skipping the edge leaves the frontier alone; slot j cannot be
            // interior yet, so the outgoing marker is clear.
            //
            // Just before its right edge, slot `i` reads: `.` and not blocked =
            // degree 0, `(` or `)` = degree 1, `.` and blocked = degree 2. A
            // Hamiltonian problem leaves no vertex at degree 0, and this edge is
            // slot `i`'s last chance at a second one — the forced down edge
            // below only fires when the slot holds a fragment end — so there the
            // skip is dropped and the edge is compulsory.
            //
            // Written as a conditional *advance* rather than a conditional
            // push: `saw` writes this successor either way, so keeping the store
            // unconditional costs it a `setcc` instead of a branch. Measured at
            // 0.7% of the in-RAM sweep at N = 18, against a `push` inside an
            // `if` — small, but this is the single hottest line in the engine.
            out[k] = Succ2::To(Compact::new(st.code, false));
            k += usize::from(
                layer.problem.allows_degree_zero() || st.blocked || sym(st.code, i) != DOT,
            );
            if st.blocked {
                return k; // slot i is interior: no third edge
            }
            let a = sym(st.code, i);
            let b = sym(st.code, j);
            // `t` is a terminal: at most one edge. Mutation testing shows this
            // guard never fires today — under `Faithful` the last row's `Leave`
            // ops make `b` provably `)` here, and under `Deferred` a state that
            // over-fills `t` can no longer reach the final state that is read
            // out. It stays because it is the rule the graph actually imposes,
            // and the layer states are about to be hashed by the integrity
            // layer, where "unreachable" is not the same as "may be wrong".
            if j + 1 == n {
                let spent = match layer.t_in {
                    TSlot::Absent => false,
                    TSlot::Closed => b == DOT,
                    TSlot::Open => b != DOT,
                };
                if spent {
                    return k;
                }
            }
            if a == OPEN && b == CLOSE {
                // An adjacent matched pair: this edge closes a cycle.
                if layer.problem != Problem::HamCycle || !closes_the_sweep(layer, n) {
                    return k;
                }
                // The single closure a Hamiltonian cycle makes, and it can only
                // be here: `v(n-1, n-1)` is a corner, so both of its edges are
                // in every Hamiltonian cycle, and the horizontal one is the last
                // edge the plan visits. Allowing an earlier closure would count
                // every 2-factor, not only the cycles that span the grid.
                let code = with_sym(with_sym(st.code, i, DOT), j, DOT);
                // `b` is `)`, so slot `j` is interior from here — though the
                // closing layer carries no marker for it to be recorded in.
                let blocked_out = layer.bp_out == Some(j);
                push(Succ2::To(Compact::new(code, blocked_out)), &mut k, out);
                return k;
            }
            let (fa, fb) = (far_end(st.code, n, i), far_end(st.code, n, j));
            debug_assert!(
                layer.problem != Problem::HamCycle
                    || (fa != FarEnd::Terminal && fb != FarEnd::Terminal),
                "the cycle problem has no terminal-linked fragments"
            );
            let mut code = with_sym(with_sym(st.code, i, DOT), j, DOT);
            let blocked_out = layer.bp_out == Some(j) && b != DOT;
            match (fa, fb) {
                (FarEnd::Terminal, FarEnd::Terminal) => {
                    // Two terminal-linked fragments joined: a full path iff
                    // nothing else is still dangling.
                    if code == 0 {
                        push(Succ2::Complete, &mut k, out);
                    }
                }
                (FarEnd::Terminal, FarEnd::Slot(p)) | (FarEnd::Slot(p), FarEnd::Terminal) => {
                    code = with_sym(code, p, CLOSE);
                    push(Succ2::To(Compact::new(code, blocked_out)), &mut k, out);
                }
                (FarEnd::Slot(p), FarEnd::Slot(q)) => {
                    debug_assert_ne!(p, q);
                    let (lo, hi) = if p < q { (p, q) } else { (q, p) };
                    code = with_sym(with_sym(code, lo, OPEN), hi, CLOSE);
                    push(Succ2::To(Compact::new(code, blocked_out)), &mut k, out);
                }
            }
        }
        Op2::Down { c, term } => {
            // The marker can only sit at `c` on a row's last column, where an
            // interior vertex behaves exactly like a free one: skip, no take.
            let carry = layer.bp_out == layer.bp_in && st.blocked;
            match sym(st.code, c) {
                DOT => {
                    // The one layer where a Hamiltonian sweep can catch a vertex
                    // leaving the frontier at degree 0. `bp_in == Some(c)` is a
                    // row's last column, the only `Down` whose marker still
                    // names slot `c` (`layer_plan` moves it to `c + 1` at every
                    // right edge), so there `.` with the marker clear *is*
                    // degree 0. At every other `Down` a `.` is degree 2: the
                    // rule above forces the right edge at a degree-0 slot, and a
                    // forced take always leaves that slot occupied — see
                    // `tests::a_forced_take_never_leaves_its_slot_empty` — so
                    // the down edge below it is forced in turn.
                    if !layer.problem.allows_degree_zero() && !st.blocked && layer.bp_in == Some(c)
                    {
                        return k;
                    }
                    let code = with_sym(st.code, c, if term { CLOSE } else { DOT });
                    push(Succ2::To(Compact::new(code, carry)), &mut k, out);
                }
                _ if term => match far_end(st.code, n, c) {
                    FarEnd::Terminal => {
                        if with_sym(st.code, c, DOT) == 0 {
                            push(Succ2::Complete, &mut k, out);
                        }
                    }
                    FarEnd::Slot(p) => {
                        let code = with_sym(with_sym(st.code, c, DOT), p, CLOSE);
                        push(Succ2::To(Compact::new(code, false)), &mut k, out);
                    }
                },
                // The fragment endpoint simply moves down into the new vertex,
                // in the same column: the code is unchanged.
                _ => push(Succ2::To(Compact::new(st.code, carry)), &mut k, out),
            }
        }
        Op2::Leave { c } => {
            debug_assert_ne!(layer.bp_in, Some(c));
            if sym(st.code, c) == DOT {
                push(Succ2::To(Compact::new(st.code, st.blocked)), &mut k, out);
            }
        }
    }
    k
}

/// The last layer of a [`Epilogue::Deferred`] plan: the horizontal edge between
/// the last two vertices of the last row.
///
/// [`layer_plan`] clears `bp_out` on exactly that layer — slot `n - 1` holds `t`
/// for the whole of the last row, so the marker never lands there — which is
/// how the plan names it without carrying an extra flag.
#[inline]
fn closes_the_sweep(layer: &Layer, n: usize) -> bool {
    matches!(layer.op, Op2::Right { i } if i + 2 == n) && layer.bp_out.is_none()
}

/// True when a layer maps every state to itself, so a sweep may skip it.
///
/// Under [`Epilogue::Deferred`] the forced down edge below slot `c` never
/// rewrites the code: an empty slot stays `.` (the new vertex has degree 1 and
/// no fragment endpoint moves), and an occupied one hands its endpoint down the
/// same column, which is the same symbol at the same index. Nor does it move
/// the blocked marker, because `layer_plan` leaves `bp` at `c + 1` across it.
/// The one exception is the row's last column, where `bp_out` is `None` and the
/// layer therefore folds the blocked block back into the main block — that is a
/// real change of family, not an identity.
///
/// [`Epilogue::Faithful`]'s `term` down edge closes the far terminal and is not
/// an identity either; the guard reads `term` rather than the epilogue so the
/// distinction is made where it lives.
///
/// The Hamiltonian degree-0 kill does not disturb this: it fires only where
/// `bp_in == Some(c)`, which is a row's last column, and there `bp_out` is
/// `None` — so the layers it prunes are exactly the ones this already rejects.
/// Checked in `tests::identity_layers_really_are_the_identity`, which runs over
/// every problem.
///
/// This is checked exhaustively rather than argued: see
/// `tests::identity_layers_really_are_the_identity`.
pub fn is_identity_layer(l: &Layer) -> bool {
    matches!(l.op, Op2::Down { term: false, .. }) && l.bp_in == l.bp_out && l.h0_in == l.h0_out
}

/// Slots whose `g` bit every transition of an op preserves, restricted to the
/// first `keff` columns.
///
/// TR §4.4: with `g(.) = 0` and `g(`(`) = g(`)`) = 1`, a right edge at columns
/// `(c, c+1)` leaves `g` alone everywhere except `c` and `c+1` — the third slot
/// it can touch is a fragment's far end, which only ever flips `(` to `)` or
/// back. A down edge writes only its own column `c` (`.` -> `)` when it reaches
/// the far terminal, otherwise nothing), and a retirement writes nothing. So the
/// `g` vector over the remaining slots is invariant, and states sharing it form
/// a group no transition escapes.
///
/// Restricting to `0 .. keff` (the left half of the rank split) is a coarsening
/// of that partition, which is all disjointness needs; the payoff is that the
/// group is then a property of a *row*, i.e. of a contiguous run of ranks.
fn key_slots(op: Op2, keff: usize) -> Vec<usize> {
    let (a, b) = match op {
        Op2::Right { i } => (i, i + 1),
        Op2::Down { c, .. } | Op2::Leave { c } => (c, c),
    };
    (0..keff).filter(|&j| j != a && j != b).collect()
}

/// How the `g`-code partition is cut into rayon tasks.
#[derive(Clone, Copy, Debug)]
pub struct ParConfig {
    /// Worker threads; `0` asks rayon for one per logical core.
    pub threads: usize,
    /// Frontier columns whose `g` bits index the partition, so at most
    /// `2^prefix_bits` (and at least `2^(prefix_bits - 2)`) tasks per layer.
    /// Capped at `(n - 1) / 2`, the shorter of the two rank half-widths.
    pub prefix_bits: usize,
    /// Layers with fewer count-array slots than this run serially.
    ///
    /// Measured, not guessed: at 20 threads the partitioned sweep is 5-8x
    /// *slower* than the serial one up to `N = 13` (2.7e5 slots), still 2x
    /// slower at `N = 14` (7.4e5), and first breaks even at `N = 15`
    /// (2.0e6 slots). Below that the per-layer rayon dispatch of 64-256 tasks
    /// costs more than the work it spreads. The default sits just above
    /// `N = 15`, so the first size that actually runs parallel is the first one
    /// that gains from it.
    pub min_slots: usize,
    /// Update one array instead of two.
    ///
    /// Each group snapshots its own rows into a per-thread scratch buffer,
    /// clears them, and then writes its successors straight back into the same
    /// array — see [`run_layer_par_inplace`]. The result is bit-identical to
    /// the double-buffered sweep at every thread count.
    ///
    /// **The saving is not a clean half, and it depends on `prefix_bits`.** A
    /// scratch buffer only ever grows and is reused, so once every worker has
    /// handled the largest group in the plan the scratch costs
    /// `threads x largest group`. Groups are very uneven, so that is a real
    /// fraction of the array: at `N = 22`, 20 threads, the largest group is
    /// 7.4% of the array at `prefix_bits = 8` — 1.5x the whole array in
    /// scratch, i.e. *worse* than double buffering — and 2.0% at the
    /// `(n - 1) / 2` cap of 11, for 0.7x the array. Run in place with
    /// `prefix_bits` at its cap, and read the price off
    /// [`Stats2::peak_scratch_slots`] rather than assuming it.
    pub in_place: bool,
}

impl Default for ParConfig {
    fn default() -> Self {
        ParConfig {
            threads: 0,
            prefix_bits: 8,
            min_slots: 1 << 21,
            in_place: false,
        }
    }
}

/// Per-layer totals, in a shape both the serial and the parallel driver return.
struct LayerTotals<W> {
    acc: W,
    transitions: u64,
    live: usize,
}

/// One end of a layer: the state family and the array indexed by it.
type Side<'a, W> = (Indexer<'a>, &'a [W]);
type SideMut<'a, W> = (Indexer<'a>, &'a mut [W]);

fn run_layer_serial<W: Weight>(
    layer: &Layer,
    n: usize,
    (ix_in, cur): Side<'_, W>,
    (ix_out, next): SideMut<'_, W>,
    ctx: W::Ctx,
) -> LayerTotals<W> {
    let zero = W::default();
    let mut acc = W::default();
    let mut transitions = 0u64;
    let mut live = 0usize;
    let mut buf = [Succ2::Complete; MAX_SUCC];
    ix_in.for_each(|rank, st| {
        let w = &cur[rank as usize];
        if *w == zero {
            return;
        }
        live += 1;
        let k = expand2_into(layer, n, st, &mut buf);
        transitions += k as u64;
        for s in buf[..k].iter() {
            match s {
                Succ2::Complete => acc.add_assign(w, ctx),
                Succ2::To(ns) => next[ix_out.rank(*ns) as usize].add_assign(w, ctx),
            }
        }
    });
    LayerTotals {
        acc,
        transitions,
        live,
    }
}

/// One layer, spread over the `g`-code groups of [`key_slots`].
///
/// **Why the writes are disjoint.** Every state of a row shares its left
/// subcode, hence its `g` bits over `slots`, so the key is a row property; rows
/// tile the count array in row order, so chaining `split_at_mut` hands each key
/// its own non-overlapping `&mut` sub-slices. A transition preserves the key, so
/// a task only ever writes rows it owns — asserted at every write under
/// `debug_assert`, which is where the test suite runs.
///
/// Determinism follows: the slot sets are disjoint whatever the thread count,
/// tasks are visited in key order when their results are folded, and the weight
/// types add associatively. The array is bit-identical for any `threads`.
fn run_layer_par<W: Weight + Send + Sync>(
    layer: &Layer,
    n: usize,
    slots: &[usize],
    (ix_in, cur): Side<'_, W>,
    (ix_out, next): SideMut<'_, W>,
    ctx: W::Ctx,
    pool: &rayon::ThreadPool,
) -> LayerTotals<W> {
    debug_assert_eq!(next.len() as u64, ix_out.size());
    let nkeys = 1usize << slots.len();

    let nrows_out = ix_out.num_rows();
    // Row indices and per-key piece indices are `u32`. Both are bounded by the
    // number of valid half subcodes — 4.8e6 at the width-28 record target — but
    // a count array past 2^32 *slots* is routine from `N = 22` on, so the two
    // limits are worth keeping visibly apart.
    assert!(
        nrows_out <= u32::MAX as usize && ix_in.num_rows() <= u32::MAX as usize,
        "row indices are stored as u32"
    );
    let mut out_key = vec![0u32; nrows_out];
    let mut local = vec![0u32; nrows_out];
    let mut pieces: Vec<Vec<&mut [W]>> = (0..nkeys).map(|_| Vec::new()).collect();
    let mut rest: &mut [W] = next;
    let mut cursor = 0u64;
    for row in 0..nrows_out {
        debug_assert_eq!(ix_out.row_start(row), cursor);
        let len = ix_out.row_len(row);
        let (head, tail) = rest.split_at_mut(len as usize);
        rest = tail;
        cursor += len;
        let k = ix_out.row_key(row, slots) as usize;
        out_key[row] = k as u32;
        local[row] = pieces[k].len() as u32;
        pieces[k].push(head);
    }
    assert!(rest.is_empty(), "rows must tile the count array");

    let mut rows_in: Vec<Vec<u32>> = (0..nkeys).map(|_| Vec::new()).collect();
    for row in 0..ix_in.num_rows() {
        rows_in[ix_in.row_key(row, slots) as usize].push(row as u32);
    }

    let tasks: Vec<(Vec<u32>, Vec<&mut [W]>)> = rows_in.into_iter().zip(pieces).collect();
    let out_key = &out_key;
    let local = &local;
    let results: Vec<(W, u64, usize)> = pool.install(|| {
        tasks
            .into_par_iter()
            .enumerate()
            .map(|(key, (rows, mut owned))| {
                for piece in owned.iter_mut() {
                    piece.fill(W::default());
                }
                let zero = W::default();
                let mut acc = W::default();
                let mut transitions = 0u64;
                let mut live = 0usize;
                let mut buf = [Succ2::Complete; MAX_SUCC];
                for &row in &rows {
                    let row = row as usize;
                    let base = ix_in.row_start(row) as usize;
                    ix_in.for_each_row(row, |off, st| {
                        let w = &cur[base + off as usize];
                        if *w == zero {
                            return;
                        }
                        live += 1;
                        let k = expand2_into(layer, n, st, &mut buf);
                        transitions += k as u64;
                        for s in buf[..k].iter() {
                            match s {
                                Succ2::Complete => acc.add_assign(w, ctx),
                                Succ2::To(ns) => {
                                    let (orow, ooff) = ix_out.locate(*ns);
                                    debug_assert_eq!(
                                        out_key[orow] as usize, key,
                                        "a transition crossed the g-code partition"
                                    );
                                    owned[local[orow] as usize][ooff as usize].add_assign(w, ctx);
                                }
                            }
                        }
                    });
                }
                (acc, transitions, live)
            })
            .collect()
    });

    let mut acc = W::default();
    let mut transitions = 0u64;
    let mut live = 0usize;
    for (a, t, l) in &results {
        acc.add_assign(a, ctx);
        transitions += t;
        live += l;
    }
    LayerTotals {
        acc,
        transitions,
        live,
    }
}

/// Grows `buf` to `need` slots without over-reserving.
///
/// The in-place scratch is a fraction of a multi-terabyte array, so the point
/// is that its capacity stays exactly what the largest group so far needed:
/// `Vec`'s amortised doubling would silently hold up to twice that.
fn fit<W: Weight>(buf: &mut Vec<W>, need: usize) {
    if buf.len() < need {
        buf.reserve_exact(need - buf.len());
        buf.resize(need, W::default());
    }
}

/// One layer over a single array: no output buffer, one scratch per thread.
///
/// **Why one array suffices.** The `g`-code partition of [`run_layer_par`] says
/// no transition leaves its group, so a group's successors land in rows the
/// group itself owns. A task can therefore copy its own rows out, clear them,
/// and expand back into the same slots without any state's input being read
/// after some other task has overwritten it. Nothing about the rank families
/// has to line up — the outgoing family may index the very same bytes
/// differently, as it does at every `Right` layer, where the blocked block's
/// elided slot moves from `c` to `c + 1`. That is what makes the TR's §4.1
/// `phi_j` compatibility conditions unnecessary here.
///
/// **Why the two families' rows line up anyway.** Both indexers are built from
/// the same pair of [`HalfTables`] whenever `h0` is unchanged, and a `bp` of
/// `None` simply drops the blocked block, so the shorter row list is a prefix
/// of the longer one, row for row. On the shared rows the `g`-key agrees too:
/// the key never reads the layer's own two columns, and every other slot sits
/// at the same offset under either elision. Both claims are asserted below at
/// every row, in release builds as well — they are cheap beside the layer's
/// work and they are exactly what the single array rests on.
#[allow(clippy::too_many_arguments)]
fn run_layer_par_inplace<W: Weight + Send + Sync>(
    layer: &Layer,
    n: usize,
    slots: &[usize],
    ix_in: Indexer<'_>,
    ix_out: Indexer<'_>,
    arr: &mut [W],
    ctx: W::Ctx,
    pool: &rayon::ThreadPool,
    scratch: &[Mutex<Vec<W>>],
) -> LayerTotals<W> {
    let n_in = ix_in.num_rows();
    let n_out = ix_out.num_rows();
    let nrows = n_in.max(n_out);
    debug_assert_eq!(arr.len() as u64, ix_in.size().max(ix_out.size()));
    assert!(nrows <= u32::MAX as usize, "row indices are stored as u32");
    let nkeys = 1usize << slots.len();

    let mut key = vec![0u32; nrows];
    let mut local = vec![0u32; nrows];
    let mut pieces: Vec<Vec<&mut [W]>> = (0..nkeys).map(|_| Vec::new()).collect();
    let mut rows_of: Vec<Vec<u32>> = (0..nkeys).map(|_| Vec::new()).collect();
    let mut rest: &mut [W] = arr;
    let mut cursor = 0u64;
    for row in 0..nrows {
        let k = if row < n_out {
            let k = ix_out.row_key(row, slots);
            if row < n_in {
                assert_eq!(ix_in.row_start(row), ix_out.row_start(row), "row {row}");
                assert_eq!(ix_in.row_len(row), ix_out.row_len(row), "row {row}");
                assert_eq!(ix_in.row_key(row, slots), k, "g-key of row {row}");
            }
            k
        } else {
            ix_in.row_key(row, slots)
        };
        let len = if row < n_out {
            ix_out.row_len(row)
        } else {
            ix_in.row_len(row)
        };
        debug_assert_eq!(
            if row < n_out {
                ix_out.row_start(row)
            } else {
                ix_in.row_start(row)
            },
            cursor
        );
        let (head, tail) = rest.split_at_mut(len as usize);
        rest = tail;
        cursor += len;
        key[row] = k;
        local[row] = pieces[k as usize].len() as u32;
        pieces[k as usize].push(head);
        rows_of[k as usize].push(row as u32);
    }
    assert!(rest.is_empty(), "rows must tile the array");

    let tasks: Vec<(Vec<u32>, Vec<&mut [W]>)> = rows_of.into_iter().zip(pieces).collect();
    let key = &key;
    let local = &local;
    let results: Vec<(W, u64, usize)> = pool.install(|| {
        tasks
            .into_par_iter()
            .enumerate()
            .map(|(group, (rows, mut owned))| {
                let slot = rayon::current_thread_index()
                    .unwrap_or(0)
                    .min(scratch.len() - 1);
                let mut held = scratch[slot].lock().expect("scratch buffer");
                let need: usize = rows
                    .iter()
                    .filter(|&&r| (r as usize) < n_in)
                    .map(|&r| ix_in.row_len(r as usize) as usize)
                    .sum();
                fit(&mut held, need);
                // Snapshot this group's incoming rows, then clear every slot it
                // owns: from here the array is output only. Rows the layer
                // grows into — the blocked block, when `bp` turns from `None`
                // to `Some` — have no input and are cleared here too, rather
                // than trusted to still hold the zeros the last shrink left.
                let mut at = 0usize;
                for (piece, &row) in owned.iter_mut().zip(&rows) {
                    if (row as usize) < n_in {
                        let len = piece.len();
                        held[at..at + len].clone_from_slice(piece);
                        at += len;
                    }
                    piece.fill(W::default());
                }
                let snap: &[W] = &held;

                let zero = W::default();
                let mut acc = W::default();
                let mut transitions = 0u64;
                let mut live = 0usize;
                let mut buf = [Succ2::Complete; MAX_SUCC];
                let mut base = 0usize;
                for &row in &rows {
                    let row = row as usize;
                    if row >= n_in {
                        continue;
                    }
                    ix_in.for_each_row(row, |off, st| {
                        let w = &snap[base + off as usize];
                        if *w == zero {
                            return;
                        }
                        live += 1;
                        let k = expand2_into(layer, n, st, &mut buf);
                        transitions += k as u64;
                        for s in buf[..k].iter() {
                            match s {
                                Succ2::Complete => acc.add_assign(w, ctx),
                                Succ2::To(ns) => {
                                    let (orow, ooff) = ix_out.locate(*ns);
                                    debug_assert_eq!(
                                        key[orow] as usize, group,
                                        "a transition crossed the g-code partition"
                                    );
                                    owned[local[orow] as usize][ooff as usize].add_assign(w, ctx);
                                }
                            }
                        }
                    });
                    base += ix_in.row_len(row) as usize;
                }
                (acc, transitions, live)
            })
            .collect()
    });

    let mut acc = W::default();
    let mut transitions = 0u64;
    let mut live = 0usize;
    for (a, t, l) in &results {
        acc.add_assign(a, ctx);
        transitions += t;
        live += l;
    }
    LayerTotals {
        acc,
        transitions,
        live,
    }
}

/// The serial in-place layer: one scratch over the whole incoming array.
///
/// Used below `ParConfig::min_slots`, and for the single layer of
/// [`Epilogue::Faithful`] where `h0` jumps to 2 — there the two families are
/// built from different tables, so the row-prefix argument
/// [`run_layer_par_inplace`] rests on does not apply and a whole-layer snapshot
/// is the honest fallback. Both cases are small: the production epilogue never
/// changes `h0`, and layers past `min_slots` never come here.
fn run_layer_serial_inplace<W: Weight>(
    layer: &Layer,
    n: usize,
    ix_in: Indexer<'_>,
    ix_out: Indexer<'_>,
    arr: &mut [W],
    ctx: W::Ctx,
    scratch: &mut Vec<W>,
) -> LayerTotals<W> {
    let in_size = ix_in.size() as usize;
    debug_assert_eq!(arr.len(), in_size.max(ix_out.size() as usize));
    fit(scratch, in_size);
    scratch[..in_size].clone_from_slice(&arr[..in_size]);
    arr.fill(W::default());

    let zero = W::default();
    let mut acc = W::default();
    let mut transitions = 0u64;
    let mut live = 0usize;
    let mut buf = [Succ2::Complete; MAX_SUCC];
    ix_in.for_each(|rank, st| {
        let w = &scratch[rank as usize];
        if *w == zero {
            return;
        }
        live += 1;
        let k = expand2_into(layer, n, st, &mut buf);
        transitions += k as u64;
        for s in buf[..k].iter() {
            match s {
                Succ2::Complete => acc.add_assign(w, ctx),
                Succ2::To(ns) => arr[ix_out.rank(*ns) as usize].add_assign(w, ctx),
            }
        }
    });
    LayerTotals {
        acc,
        transitions,
        live,
    }
}

/// The state the sweep starts from.
///
/// The path problems put `s` at slot 0 as a degree-0 terminal, i.e. the single
/// unmatched `)`; the cycle problem has no terminal, so it starts from the empty
/// code — which the degree-0 rule immediately forces off the first right edge.
pub fn initial_state(problem: Problem) -> Compact {
    match problem {
        Problem::HamCycle => Compact::new(0, false),
        _ => Compact::new(u64::from(CLOSE), false),
    }
}

/// The state whose weight is the answer under [`Epilogue::Deferred`].
///
/// For the path problems: "everything settled, the s-fragment's open end sitting
/// on `t`". For the cycle problem: everything settled and nothing dangling,
/// which — because [`expand2_into`] admits the closure on the sweep's last layer
/// alone — can only be one cycle through every vertex.
///
/// Shared with the out-of-core engine so the two cannot drift.
pub fn deferred_target(problem: Problem, n: usize) -> Compact {
    match problem {
        Problem::HamCycle => Compact::new(0, false),
        _ => Compact::new(u64::from(CLOSE) << (2 * (n - 1)), false),
    }
}

/// Runs the compact sweep, calling `hook(layer_index, indexer, weights, acc)`
/// before every layer and once after the last one.
pub fn sweep2_with_hook<W: Weight + Send + Sync>(
    n_cells: usize,
    problem: Problem,
    mode: Epilogue,
    hook: impl FnMut(usize, &Indexer, &[W], &W),
) -> Sweep2Result<W> {
    sweep2_core(n_cells, problem, mode, None, W::Ctx::default(), hook)
}

/// [`sweep2_with_hook`] with the weight arithmetic's runtime parameters, e.g.
/// the prime pair of a [`crate::weight::Packed2`] pass.
pub fn sweep2_with_hook_ctx<W: Weight + Send + Sync>(
    n_cells: usize,
    problem: Problem,
    mode: Epilogue,
    ctx: W::Ctx,
    hook: impl FnMut(usize, &Indexer, &[W], &W),
) -> Sweep2Result<W> {
    sweep2_core(n_cells, problem, mode, None, ctx, hook)
}

/// [`sweep2_with_hook`] over rayon, partitioned by the `g`-code of TR §4.4.
///
/// The result is bit-identical to the serial sweep for every `cfg.threads`.
pub fn sweep2_par_with_hook<W: Weight + Send + Sync>(
    n_cells: usize,
    problem: Problem,
    mode: Epilogue,
    cfg: ParConfig,
    hook: impl FnMut(usize, &Indexer, &[W], &W),
) -> Sweep2Result<W> {
    sweep2_core(n_cells, problem, mode, Some(cfg), W::Ctx::default(), hook)
}

/// [`sweep2_par_with_hook`] with the weight arithmetic's runtime parameters.
pub fn sweep2_par_with_hook_ctx<W: Weight + Send + Sync>(
    n_cells: usize,
    problem: Problem,
    mode: Epilogue,
    cfg: ParConfig,
    ctx: W::Ctx,
    hook: impl FnMut(usize, &Indexer, &[W], &W),
) -> Sweep2Result<W> {
    sweep2_core(n_cells, problem, mode, Some(cfg), ctx, hook)
}

pub fn sweep2_par<W: Weight + Send + Sync>(
    n_cells: usize,
    problem: Problem,
    mode: Epilogue,
    cfg: ParConfig,
) -> Sweep2Result<W> {
    sweep2_par_with_hook(n_cells, problem, mode, cfg, |_, _, _: &[W], _| {})
}

/// [`sweep2_par`] with the weight arithmetic's runtime parameters.
pub fn sweep2_par_ctx<W: Weight + Send + Sync>(
    n_cells: usize,
    problem: Problem,
    mode: Epilogue,
    cfg: ParConfig,
    ctx: W::Ctx,
) -> Sweep2Result<W> {
    sweep2_par_with_hook_ctx(n_cells, problem, mode, cfg, ctx, |_, _, _: &[W], _| {})
}

/// OEIS A007764 through the parallel compact engine.
pub fn count_paths2_par<W: Weight + Send + Sync>(n_cells: usize, cfg: ParConfig) -> W {
    sweep2_par::<W>(n_cells, Problem::Saw, Epilogue::Deferred, cfg).acc
}

/// [`count_paths2_par`] with the weight arithmetic's runtime parameters.
pub fn count_paths2_par_ctx<W: Weight + Send + Sync>(
    n_cells: usize,
    cfg: ParConfig,
    ctx: W::Ctx,
) -> W {
    sweep2_par_ctx::<W>(n_cells, Problem::Saw, Epilogue::Deferred, cfg, ctx).acc
}

fn sweep2_core<W: Weight + Send + Sync>(
    n_cells: usize,
    problem: Problem,
    mode: Epilogue,
    cfg: Option<ParConfig>,
    ctx: W::Ctx,
    mut hook: impl FnMut(usize, &Indexer, &[W], &W),
) -> Sweep2Result<W> {
    if n_cells == 0 {
        // A 1x1 vertex grid has s == t; the frontier DP does not model it, and
        // `engine::count_paths(0)` returns 0 for the same reason.
        return Sweep2Result {
            acc: W::default(),
            stats: Stats2::default(),
        };
    }
    let n = n_cells + 1;
    let tables = Tables::new(n, problem, mode);
    let plan = layer_plan(n, problem, mode);

    // The partition lives in the left half of the rank split, and the blocked
    // sub-space is one slot narrower, so `(n - 1) / 2` is the ceiling on both.
    let keff = cfg.map_or(0, |c| {
        assert!(c.prefix_bits <= 16, "prefix wider than the key type");
        c.prefix_bits.min((n - 1) / 2)
    });
    let pool = cfg.map(|c| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(c.threads)
            .build()
            .expect("rayon thread pool")
    });

    let in_place = cfg.is_some_and(|c| c.in_place);
    let start = tables.indexer(problem.h0(), None);
    // In place the one array has to hold every family the plan visits, not just
    // the first: `bp` alternates between the main block and main-plus-blocked,
    // and `Epilogue::Faithful` widens the family again in the last row.
    let arena = if in_place {
        plan.iter()
            .map(|l| {
                tables
                    .indexer(l.h0_in, l.bp_in)
                    .size()
                    .max(tables.indexer(l.h0_out, l.bp_out).size())
            })
            .max()
            .expect("non-empty plan") as usize
    } else {
        start.size() as usize
    };
    let mut cur: Vec<W> = vec![W::default(); arena];
    cur[start.rank(initial_state(problem)) as usize] = W::one(ctx);

    // One scratch per pool thread, reused across every group of every layer, so
    // the in-place hot path never allocates.
    let scratch: Vec<Mutex<Vec<W>>> = match (&pool, in_place) {
        (Some(p), true) => (0..p.current_num_threads())
            .map(|_| Mutex::new(Vec::new()))
            .collect(),
        _ => Vec::new(),
    };
    let mut serial_scratch: Vec<W> = Vec::new();

    let mut next: Vec<W> = Vec::new();
    let mut acc = W::default();
    let mut stats = Stats2::default();
    let zero = W::default();

    for (k, layer) in plan.iter().enumerate() {
        let ix_in = tables.indexer(layer.h0_in, layer.bp_in);
        let ix_out = tables.indexer(layer.h0_out, layer.bp_out);
        let in_size = ix_in.size() as usize;
        let out_size = ix_out.size() as usize;
        debug_assert!(in_place || cur.len() == in_size);
        hook(k, &ix_in, &cur[..in_size], &acc);

        stats.peak_slots = stats.peak_slots.max(in_size);

        if !in_place && next.len() != out_size {
            next.clear();
            next.resize(out_size, W::default());
        }

        let slots = key_slots(layer.op, keff);
        let parallel = match (&pool, cfg) {
            // One group is no partition at all, and a small layer loses more to
            // the split-and-collect than it gains.
            (Some(_), Some(c)) => !slots.is_empty() && in_size >= c.min_slots,
            _ => false,
        };
        let totals = if in_place {
            let span = in_size.max(out_size);
            // A layer that changes `h0` re-indexes the array through a
            // different pair of tables, so the row-prefix argument fails and the
            // whole-layer snapshot takes over. Only `Faithful` ever does this,
            // once, on the first down edge that reaches `t`.
            if parallel && layer.h0_in == layer.h0_out {
                let pool = pool.as_ref().expect("checked above");
                run_layer_par_inplace(
                    layer,
                    n,
                    &slots,
                    ix_in,
                    ix_out,
                    &mut cur[..span],
                    ctx,
                    pool,
                    &scratch,
                )
            } else {
                run_layer_serial_inplace(
                    layer,
                    n,
                    ix_in,
                    ix_out,
                    &mut cur[..span],
                    ctx,
                    &mut serial_scratch,
                )
            }
        } else if parallel {
            let pool = pool.as_ref().expect("checked above");
            run_layer_par(
                layer,
                n,
                &slots,
                (ix_in, &cur),
                (ix_out, &mut next),
                ctx,
                pool,
            )
        } else {
            next.fill(W::default());
            run_layer_serial(layer, n, (ix_in, &cur), (ix_out, &mut next), ctx)
        };
        acc.add_assign(&totals.acc, ctx);
        stats.transitions += totals.transitions;
        stats.peak_states = stats.peak_states.max(totals.live);
        if !in_place {
            std::mem::swap(&mut cur, &mut next);
        }
    }

    let last = plan.last().expect("non-empty plan");
    let ix_end = tables.indexer(last.h0_out, last.bp_out);
    let end_size = ix_end.size() as usize;
    hook(plan.len(), &ix_end, &cur[..end_size], &acc);
    stats.peak_slots = stats.peak_slots.max(end_size);
    stats.peak_states = stats
        .peak_states
        .max(cur[..end_size].iter().filter(|w| **w != zero).count());
    stats.peak_scratch_slots = serial_scratch.capacity()
        + scratch
            .iter()
            .map(|s| s.lock().expect("scratch buffer").capacity())
            .sum::<usize>();

    if mode == Epilogue::Deferred {
        acc = cur[ix_end.rank(deferred_target(problem, n)) as usize].clone();
    }

    Sweep2Result { acc, stats }
}

pub fn sweep2<W: Weight + Send + Sync>(
    n_cells: usize,
    problem: Problem,
    mode: Epilogue,
) -> Sweep2Result<W> {
    sweep2_with_hook(n_cells, problem, mode, |_, _, _: &[W], _| {})
}

/// [`sweep2`] with the weight arithmetic's runtime parameters.
pub fn sweep2_ctx<W: Weight + Send + Sync>(
    n_cells: usize,
    problem: Problem,
    mode: Epilogue,
    ctx: W::Ctx,
) -> Sweep2Result<W> {
    sweep2_with_hook_ctx(n_cells, problem, mode, ctx, |_, _, _: &[W], _| {})
}

/// OEIS A007764 via the compact engine: corner-to-corner self-avoiding paths on
/// an `N x N` grid of cells.
pub fn count_paths2<W: Weight + Send + Sync>(n_cells: usize) -> W {
    sweep2::<W>(n_cells, Problem::Saw, Epilogue::Deferred).acc
}

/// [`count_paths2`] with the weight arithmetic's runtime parameters.
pub fn count_paths2_ctx<W: Weight + Send + Sync>(n_cells: usize, ctx: W::Ctx) -> W {
    sweep2_ctx::<W>(n_cells, Problem::Saw, Epilogue::Deferred, ctx).acc
}

/// Slots each `g`-code group reads, for every distinct partition shape the plan
/// visits, as `(first layer with that shape, sizes by group)`.
///
/// The in-place sweep's scratch is bounded by these: a task snapshots one
/// group's incoming rows, so the memory it holds is that group's size and the
/// worst case for the whole sweep is the `threads` largest groups of any one
/// shape. Uneven groups are expected — a `g`-pattern with more parentheses
/// covers more left subcodes — so the distribution, not the mean, is what
/// decides whether a single array is really cheaper than two.
///
/// The shape is `(h0, bp, key slots)`, of which the plan has only a few dozen,
/// so this walks the row table once per shape rather than once per layer.
pub fn group_input_sizes(
    n_cells: usize,
    problem: Problem,
    mode: Epilogue,
    cfg: ParConfig,
) -> Vec<(usize, Vec<u64>)> {
    if n_cells == 0 {
        return Vec::new();
    }
    let n = n_cells + 1;
    let tables = Tables::new(n, problem, mode);
    let plan = layer_plan(n, problem, mode);
    let keff = cfg.prefix_bits.min((n - 1) / 2);

    let mut seen: Vec<(usize, Option<usize>, Vec<usize>)> = Vec::new();
    let mut out = Vec::new();
    for (k, layer) in plan.iter().enumerate() {
        let shape = (layer.h0_in, layer.bp_in, key_slots(layer.op, keff));
        if seen.contains(&shape) {
            continue;
        }
        let ix = tables.indexer(layer.h0_in, layer.bp_in);
        let mut sizes = vec![0u64; 1usize << shape.2.len()];
        for row in 0..ix.num_rows() {
            sizes[ix.row_key(row, &shape.2) as usize] += ix.row_len(row);
        }
        assert_eq!(
            sizes.iter().sum::<u64>(),
            ix.size(),
            "groups must tile the layer's array"
        );
        seen.push(shape);
        out.push((k, sizes));
    }
    out
}

/// Closed-form size of the count array for `n_cells`, with `n = n_cells + 1`.
/// [`Epilogue::Deferred`] attains it exactly.
///
/// The path problems run in the `h0 = 1` family, whose main block is
/// `M_{n+1} - M_n` and whose blocked block is `M_n - M_{n-1}` (TR eq. 4). The
/// cycle problem runs in `h0 = 0`, where the two blocks are the plain Motzkin
/// numbers `M_n` and `M_{n-1}` — about half the size at the same width, which is
/// why a cycle record reaches one grid row further for the same memory.
pub fn state_space(problem: Problem, n_cells: usize) -> u128 {
    let n = n_cells + 1;
    match problem {
        Problem::Saw | Problem::HamPath => motzkin::motzkin(n + 1) - motzkin::motzkin(n - 1),
        Problem::HamCycle => motzkin::motzkin(n) + motzkin::motzkin(n - 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state2::sym;

    /// The three problems, each with every epilogue it supports.
    const PLANS: [(Problem, Epilogue); 4] = [
        (Problem::Saw, Epilogue::Faithful),
        (Problem::Saw, Epilogue::Deferred),
        (Problem::HamPath, Epilogue::Deferred),
        (Problem::HamCycle, Epilogue::Deferred),
    ];

    #[test]
    fn plan_families_chain_up() {
        for n in 2..=8usize {
            for (problem, mode) in PLANS {
                let plan = layer_plan(n, problem, mode);
                for w in plan.windows(2) {
                    assert_eq!(w[0].bp_out, w[1].bp_in, "bp chain, n = {n}, {mode:?}");
                    assert_eq!(w[0].h0_out, w[1].h0_in, "h0 chain, n = {n}, {mode:?}");
                    assert_eq!(w[0].t_out, w[1].t_in, "t chain, n = {n}, {mode:?}");
                }
                assert_eq!(plan[0].bp_in, None);
                assert_eq!(plan[0].h0_in, problem.h0());
                assert_eq!(plan.last().expect("layers").bp_out, None);
                assert!(plan.iter().all(|l| l.problem == problem));
            }
            // Faithful: n-1 rights plus one down or leave per column, per row.
            assert_eq!(
                layer_plan(n, Problem::Saw, Epilogue::Faithful).len(),
                n * (n - 1) + n * n
            );
            // Deferred drops the last row's `Leave` layers.
            assert_eq!(
                layer_plan(n, Problem::Saw, Epilogue::Deferred).len(),
                2 * n * (n - 1)
            );
            assert_eq!(
                layer_plan(n, Problem::Saw, Epilogue::Faithful)
                    .last()
                    .expect("layers")
                    .h0_out,
                2
            );
            assert!(
                layer_plan(n, Problem::Saw, Epilogue::Deferred)
                    .iter()
                    .all(|l| l.h0_in == 1 && l.h0_out == 1)
            );
        }
    }

    /// The cycle problem has no terminals anywhere in its plan, and exactly one
    /// layer — the last — may close a cycle.
    #[test]
    fn the_cycle_plan_carries_no_terminal() {
        for n in 2..=9usize {
            let plan = layer_plan(n, Problem::HamCycle, Epilogue::Deferred);
            assert_eq!(plan.len(), 2 * n * (n - 1));
            assert!(plan.iter().all(|l| l.h0_in == 0 && l.h0_out == 0), "n {n}");
            assert!(
                plan.iter()
                    .all(|l| l.t_in == TSlot::Absent && l.t_out == TSlot::Absent),
                "n {n}"
            );
            assert!(
                !plan
                    .iter()
                    .any(|l| matches!(l.op, Op2::Down { term: true, .. })),
                "n {n}"
            );
            assert_eq!(
                plan.iter().filter(|l| closes_the_sweep(l, n)).count(),
                1,
                "n {n}"
            );
            assert!(closes_the_sweep(plan.last().expect("layers"), n), "n {n}");
        }
    }

    /// The blocked marker names a `Down` layer's own column only at a row's last
    /// one — which is what makes the Hamiltonian degree-0 kill a single-layer
    /// rule rather than one the whole plan has to carry.
    #[test]
    fn a_down_layer_names_its_own_column_only_at_the_row_end() {
        for n in 2..=9usize {
            for (problem, mode) in PLANS {
                for l in layer_plan(n, problem, mode) {
                    let Op2::Down { c, .. } = l.op else { continue };
                    assert_eq!(
                        l.bp_in == Some(c),
                        c + 1 == n,
                        "n {n}, {problem:?}/{mode:?}, Down {c}"
                    );
                    if c + 1 == n {
                        assert_eq!(l.bp_out, None, "n {n}, Down {c} keeps a marker");
                    }
                }
            }
        }
    }

    /// The other half of the Hamiltonian degree-0 argument: a forced right edge
    /// always leaves its own slot occupied, so the forced down edge below fires
    /// and the vertex reaches degree 2. Without this, a `.` at an ordinary
    /// `Down` layer could still be a degree-0 vertex and the kill at
    /// `Down{n-1}` would not be enough.
    #[test]
    fn a_forced_take_never_leaves_its_slot_empty() {
        for n in 3..=8usize {
            for problem in [Problem::HamPath, Problem::HamCycle] {
                let tables = Tables::new(n, problem, Epilogue::Deferred);
                for layer in layer_plan(n, problem, Epilogue::Deferred) {
                    let Op2::Right { i } = layer.op else { continue };
                    let ix = tables.indexer(layer.h0_in, layer.bp_in);
                    let mut buf = Vec::new();
                    ix.for_each(|_, st| {
                        if st.blocked || sym(st.code, i) != DOT {
                            return;
                        }
                        expand2(&layer, n, st, &mut buf);
                        for succ in &buf {
                            match succ {
                                Succ2::To(ns) => assert_ne!(
                                    sym(ns.code, i),
                                    DOT,
                                    "n {n}, {problem:?}, {:?} left slot {i} empty",
                                    layer.op
                                ),
                                Succ2::Complete => {
                                    panic!("n {n}, {problem:?}: a degree-0 slot completed a path")
                                }
                            }
                        }
                    });
                }
            }
        }
    }

    #[test]
    fn deferred_array_matches_the_closed_form() {
        for problem in [Problem::Saw, Problem::HamPath, Problem::HamCycle] {
            for n_cells in 1..=10usize {
                let res = sweep2::<crate::weight::Mp61>(n_cells, problem, Epilogue::Deferred);
                assert_eq!(
                    res.stats.peak_slots as u128,
                    state_space(problem, n_cells),
                    "{problem:?} array size at N = {n_cells}"
                );
                // The Motzkin closed form against the transfer-matrix count of
                // the same family, which is the check that would catch an `h0`
                // mix-up between the two problems.
                assert_eq!(
                    state_space(problem, n_cells) as u64,
                    motzkin::layer_space(n_cells + 1, problem.h0(), true),
                    "{problem:?} closed form at N = {n_cells}"
                );
            }
        }
    }

    /// The faithful last row needs the larger `h0 = 2` family. Recorded here so
    /// the gap is a checked fact rather than a footnote.
    #[test]
    fn faithful_array_exceeds_the_closed_form_from_n8() {
        for n_cells in 8..=10usize {
            let res = sweep2::<crate::weight::Mp61>(n_cells, Problem::Saw, Epilogue::Faithful);
            assert!(
                res.stats.peak_slots as u128 > state_space(Problem::Saw, n_cells),
                "N = {n_cells}"
            );
        }
        for n_cells in 1..=6usize {
            let res = sweep2::<crate::weight::Mp61>(n_cells, Problem::Saw, Epilogue::Faithful);
            assert_eq!(
                res.stats.peak_slots as u128,
                state_space(Problem::Saw, n_cells)
            );
        }
    }

    /// [`is_identity_layer`] must be exact in both directions: every layer it
    /// accepts maps each state of its family to itself, and every layer it
    /// rejects moves at least one state. Half of a `Deferred` plan's layers are
    /// identities, so the out-of-core engine skips them; if this ever lends the
    /// name to a layer that does something, that engine drops work silently.
    #[test]
    fn identity_layers_really_are_the_identity() {
        for n in 3..=9usize {
            for (problem, mode) in PLANS {
                let tables = Tables::new(n, problem, mode);
                let mut identities = 0usize;
                for layer in layer_plan(n, problem, mode) {
                    let ix = tables.indexer(layer.h0_in, layer.bp_in);
                    let mut buf = Vec::new();
                    let mut moved = false;
                    ix.for_each(|_, st| {
                        expand2(&layer, n, st, &mut buf);
                        if buf.as_slice() != [Succ2::To(st)] {
                            moved = true;
                        }
                    });
                    if is_identity_layer(&layer) {
                        assert!(
                            !moved,
                            "n {n}, {problem:?}/{mode:?}, {:?} is not an identity",
                            layer.op
                        );
                        identities += 1;
                    } else {
                        assert!(
                            moved,
                            "n {n}, {problem:?}/{mode:?}, {:?} is an unflagged identity",
                            layer.op
                        );
                    }
                }
                if mode == Epilogue::Deferred {
                    // Every row but the last contributes Down(0) .. Down(n-2).
                    assert_eq!(identities, (n - 1) * (n - 1), "n {n}, {problem:?}");
                }
            }
        }
    }

    #[test]
    fn both_epilogues_agree() {
        for n_cells in 1..=11usize {
            let a = sweep2::<crate::weight::Mp61>(n_cells, Problem::Saw, Epilogue::Faithful).acc;
            let b = sweep2::<crate::weight::Mp61>(n_cells, Problem::Saw, Epilogue::Deferred).acc;
            assert_eq!(a, b, "N = {n_cells}");
        }
    }

    /// The Hamiltonian problems are only implemented for the deferred epilogue,
    /// and the plan says so rather than quietly building a plan that is wrong.
    #[test]
    #[should_panic(expected = "deferred epilogue only")]
    fn the_faithful_epilogue_refuses_the_hamiltonian_problems() {
        layer_plan(6, Problem::HamCycle, Epilogue::Faithful);
    }

    #[test]
    fn problem_tags_round_trip() {
        for problem in [Problem::Saw, Problem::HamPath, Problem::HamCycle] {
            assert_eq!(Problem::parse(problem.tag()), Some(problem));
        }
        assert_eq!(Problem::parse("hamiltonian"), None);
    }
}
