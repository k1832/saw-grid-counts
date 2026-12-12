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

use crate::motzkin;
use crate::rank::{HalfTables, Indexer};
use crate::state2::{CLOSE, Compact, DOT, FarEnd, OPEN, far_end, sym, with_sym};
use crate::weight::Weight;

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
    pub bp_in: Option<usize>,
    pub bp_out: Option<usize>,
    pub h0_in: usize,
    pub h0_out: usize,
    pub t_in: TSlot,
    pub t_out: TSlot,
}

/// The layer schedule for an `n x n` vertex grid (`n = N + 1` cells per side).
pub fn layer_plan(n: usize, mode: Epilogue) -> Vec<Layer> {
    assert!(n >= 2, "grid needs at least 2 vertices per side");
    let mut plan = Vec::with_capacity(2 * n * n);
    let mut bp: Option<usize> = None;
    let mut h0 = 1usize;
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
                        bp_in: bp,
                        bp_out: bp,
                        h0_in: h0,
                        h0_out: h0,
                        t_in: t,
                        t_out: t,
                    });
                }
            } else {
                let reaches_t = r + 2 == n && c + 1 == n;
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

/// Rank tables for every family the sweep visits: widths `n` and `n - 1`, start
/// heights 1 and 2.
pub struct Tables {
    pub n: usize,
    one: (HalfTables, HalfTables),
    two: Option<(HalfTables, HalfTables)>,
}

impl Tables {
    /// Only [`Epilogue::Faithful`] ever reaches `h0 = 2`, and those tables are
    /// the same size as the `h0 = 1` pair, so building them unconditionally
    /// would double table memory and build time for nothing.
    pub fn new(n: usize, mode: Epilogue) -> Self {
        Tables {
            n,
            one: (HalfTables::new(n, 1), HalfTables::new(n - 1, 1)),
            two: (mode == Epilogue::Faithful)
                .then(|| (HalfTables::new(n, 2), HalfTables::new(n - 1, 2))),
        }
    }

    pub fn indexer(&self, h0: usize, bp: Option<usize>) -> Indexer<'_> {
        let (main, elided) = match h0 {
            1 => &self.one,
            _ => self
                .two
                .as_ref()
                .expect("this epilogue never reaches two terminal-linked fragments"),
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
}

pub struct Sweep2Result<W> {
    pub acc: W,
    pub stats: Stats2,
}

enum Succ2 {
    Complete,
    To(Compact),
}

fn expand2(layer: &Layer, n: usize, st: Compact, out: &mut Vec<Succ2>) {
    out.clear();
    match layer.op {
        Op2::Right { i } => {
            let j = i + 1;
            debug_assert!(layer.bp_in.is_none() || layer.bp_in == Some(i));
            // Skipping the edge leaves the frontier alone; slot j cannot be
            // interior yet, so the outgoing marker is clear.
            out.push(Succ2::To(Compact::new(st.code, false)));
            if st.blocked {
                return; // slot i is interior: no third edge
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
                    return;
                }
            }
            if a == OPEN && b == CLOSE {
                return; // adjacent matched pair: would close a cycle
            }
            let (fa, fb) = (far_end(st.code, n, i), far_end(st.code, n, j));
            let mut code = with_sym(with_sym(st.code, i, DOT), j, DOT);
            let blocked_out = layer.bp_out == Some(j) && b != DOT;
            match (fa, fb) {
                (FarEnd::Terminal, FarEnd::Terminal) => {
                    // Two terminal-linked fragments joined: a full path iff
                    // nothing else is still dangling.
                    if code == 0 {
                        out.push(Succ2::Complete);
                    }
                }
                (FarEnd::Terminal, FarEnd::Slot(p)) | (FarEnd::Slot(p), FarEnd::Terminal) => {
                    code = with_sym(code, p, CLOSE);
                    out.push(Succ2::To(Compact::new(code, blocked_out)));
                }
                (FarEnd::Slot(p), FarEnd::Slot(q)) => {
                    debug_assert_ne!(p, q);
                    let (lo, hi) = if p < q { (p, q) } else { (q, p) };
                    code = with_sym(with_sym(code, lo, OPEN), hi, CLOSE);
                    out.push(Succ2::To(Compact::new(code, blocked_out)));
                }
            }
        }
        Op2::Down { c, term } => {
            // The marker can only sit at `c` on a row's last column, where an
            // interior vertex behaves exactly like a free one: skip, no take.
            let carry = layer.bp_out == layer.bp_in && st.blocked;
            match sym(st.code, c) {
                DOT => {
                    let code = with_sym(st.code, c, if term { CLOSE } else { DOT });
                    out.push(Succ2::To(Compact::new(code, carry)));
                }
                _ if term => match far_end(st.code, n, c) {
                    FarEnd::Terminal => {
                        if with_sym(st.code, c, DOT) == 0 {
                            out.push(Succ2::Complete);
                        }
                    }
                    FarEnd::Slot(p) => {
                        let code = with_sym(with_sym(st.code, c, DOT), p, CLOSE);
                        out.push(Succ2::To(Compact::new(code, false)));
                    }
                },
                // The fragment endpoint simply moves down into the new vertex,
                // in the same column: the code is unchanged.
                _ => out.push(Succ2::To(Compact::new(st.code, carry))),
            }
        }
        Op2::Leave { c } => {
            debug_assert_ne!(layer.bp_in, Some(c));
            if sym(st.code, c) == DOT {
                out.push(Succ2::To(Compact::new(st.code, st.blocked)));
            }
        }
    }
}

/// Runs the compact sweep, calling `hook(layer_index, indexer, weights, acc)`
/// before every layer and once after the last one.
pub fn sweep2_with_hook<W: Weight>(
    n_cells: usize,
    mode: Epilogue,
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
    let tables = Tables::new(n, mode);
    let plan = layer_plan(n, mode);

    let start = tables.indexer(1, None);
    let mut cur: Vec<W> = vec![W::default(); start.size() as usize];
    // Initial frontier: `s` at slot 0 as a degree-0 terminal, i.e. the single
    // unmatched `)`; every other slot free.
    cur[start.rank(Compact::new(u64::from(CLOSE), false)) as usize] = W::one();

    let mut next: Vec<W> = Vec::new();
    let mut acc = W::default();
    let mut stats = Stats2::default();
    let mut buf: Vec<Succ2> = Vec::with_capacity(2);
    let zero = W::default();

    for (k, layer) in plan.iter().enumerate() {
        let ix_in = tables.indexer(layer.h0_in, layer.bp_in);
        let ix_out = tables.indexer(layer.h0_out, layer.bp_out);
        debug_assert_eq!(cur.len() as u64, ix_in.size());
        hook(k, &ix_in, &cur, &acc);

        stats.peak_slots = stats.peak_slots.max(cur.len());

        let out_size = ix_out.size() as usize;
        if next.len() == out_size {
            next.fill(W::default());
        } else {
            next.clear();
            next.resize(out_size, W::default());
        }
        let mut live = 0usize;
        {
            let (next, acc, stats, buf) = (&mut next, &mut acc, &mut stats, &mut buf);
            let cur = &cur;
            let live = &mut live;
            ix_in.for_each(|rank, st| {
                let w = &cur[rank as usize];
                if *w == zero {
                    return;
                }
                *live += 1;
                expand2(layer, n, st, buf);
                stats.transitions += buf.len() as u64;
                for s in buf.iter() {
                    match s {
                        Succ2::Complete => acc.add_assign(w),
                        Succ2::To(ns) => next[ix_out.rank(*ns) as usize].add_assign(w),
                    }
                }
            });
        }
        stats.peak_states = stats.peak_states.max(live);
        std::mem::swap(&mut cur, &mut next);
    }

    let last = plan.last().expect("non-empty plan");
    let ix_end = tables.indexer(last.h0_out, last.bp_out);
    hook(plan.len(), &ix_end, &cur, &acc);
    stats.peak_slots = stats.peak_slots.max(cur.len());
    stats.peak_states = stats
        .peak_states
        .max(cur.iter().filter(|w| **w != zero).count());

    if mode == Epilogue::Deferred {
        // The completed paths are the single state "everything settled, the
        // s-fragment's open end sitting on t".
        let target = Compact::new(u64::from(CLOSE) << (2 * (n - 1)), false);
        acc = cur[ix_end.rank(target) as usize].clone();
    }

    Sweep2Result { acc, stats }
}

pub fn sweep2<W: Weight>(n_cells: usize, mode: Epilogue) -> Sweep2Result<W> {
    sweep2_with_hook(n_cells, mode, |_, _, _: &[W], _| {})
}

/// OEIS A007764 via the compact engine: corner-to-corner self-avoiding paths on
/// an `N x N` grid of cells.
pub fn count_paths2<W: Weight>(n_cells: usize) -> W {
    sweep2::<W>(n_cells, Epilogue::Deferred).acc
}

/// Closed-form size of the count array for `n_cells`: `M_{n+1} - M_{n-1}` with
/// `n = n_cells + 1` (TR eq. 4). [`Epilogue::Deferred`] attains it exactly.
pub fn state_space(n_cells: usize) -> u128 {
    let n = n_cells + 1;
    motzkin::motzkin(n + 1) - motzkin::motzkin(n - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_families_chain_up() {
        for n in 2..=8usize {
            for mode in [Epilogue::Faithful, Epilogue::Deferred] {
                let plan = layer_plan(n, mode);
                for w in plan.windows(2) {
                    assert_eq!(w[0].bp_out, w[1].bp_in, "bp chain, n = {n}, {mode:?}");
                    assert_eq!(w[0].h0_out, w[1].h0_in, "h0 chain, n = {n}, {mode:?}");
                    assert_eq!(w[0].t_out, w[1].t_in, "t chain, n = {n}, {mode:?}");
                }
                assert_eq!(plan[0].bp_in, None);
                assert_eq!(plan[0].h0_in, 1);
                assert_eq!(plan.last().expect("layers").bp_out, None);
            }
            // Faithful: n-1 rights plus one down or leave per column, per row.
            assert_eq!(layer_plan(n, Epilogue::Faithful).len(), n * (n - 1) + n * n);
            // Deferred drops the last row's `Leave` layers.
            assert_eq!(layer_plan(n, Epilogue::Deferred).len(), 2 * n * (n - 1));
            assert_eq!(
                layer_plan(n, Epilogue::Faithful)
                    .last()
                    .expect("layers")
                    .h0_out,
                2
            );
            assert!(
                layer_plan(n, Epilogue::Deferred)
                    .iter()
                    .all(|l| l.h0_in == 1 && l.h0_out == 1)
            );
        }
    }

    #[test]
    fn deferred_array_matches_the_closed_form() {
        for n_cells in 1..=10usize {
            let res = sweep2::<crate::weight::Mp61>(n_cells, Epilogue::Deferred);
            assert_eq!(
                res.stats.peak_slots as u128,
                state_space(n_cells),
                "array size at N = {n_cells}"
            );
        }
    }

    /// The faithful last row needs the larger `h0 = 2` family. Recorded here so
    /// the gap is a checked fact rather than a footnote.
    #[test]
    fn faithful_array_exceeds_the_closed_form_from_n8() {
        for n_cells in 8..=10usize {
            let res = sweep2::<crate::weight::Mp61>(n_cells, Epilogue::Faithful);
            assert!(
                res.stats.peak_slots as u128 > state_space(n_cells),
                "N = {n_cells}"
            );
        }
        for n_cells in 1..=6usize {
            let res = sweep2::<crate::weight::Mp61>(n_cells, Epilogue::Faithful);
            assert_eq!(res.stats.peak_slots as u128, state_space(n_cells));
        }
    }

    #[test]
    fn both_epilogues_agree() {
        for n_cells in 1..=11usize {
            let a = sweep2::<crate::weight::Mp61>(n_cells, Epilogue::Faithful).acc;
            let b = sweep2::<crate::weight::Mp61>(n_cells, Epilogue::Deferred).acc;
            assert_eq!(a, b, "N = {n_cells}");
        }
    }
}
