//! Mate-encoded frontier DP for corner-to-corner self-avoiding paths.
//!
//! A direct port of `engine.py`; the transition rules and the sweep order are
//! intentionally identical statement for statement.

use rustc_hash::FxHashMap;

use crate::state::{D, E, F, MAX_SLOTS, State, T, X, is_settled, partner_code, partner_of};
use crate::weight::Weight;

/// Grid and boundary handling for one sweep.
#[derive(Clone, Debug)]
pub struct SweepConfig {
    pub nrows: usize,
    pub ncols: usize,
    /// Vertices where a path must start or end, as `(row, col)`.
    pub terminals: Vec<(usize, usize)>,
    /// Leave last-row vertices on the frontier instead of retiring them to `X`.
    pub keep_last_row: bool,
    /// Consider horizontal edges within the last row.
    pub last_row_rights: bool,
}

impl SweepConfig {
    /// The A007764 setup: an `N x N` grid of cells, terminals at the two
    /// opposite corners of the `(N+1) x (N+1)` vertex grid.
    pub fn corner_to_corner(n_cells: usize) -> Self {
        let n = n_cells + 1;
        SweepConfig {
            nrows: n,
            ncols: n,
            terminals: vec![(0, 0), (n - 1, n - 1)],
            keep_last_row: false,
            last_row_rights: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Largest number of live mate-states held between layers (excludes ACC).
    pub peak_states: usize,
    /// Successor edges emitted across the whole sweep. ACC is held in a
    /// separate accumulator rather than in the map, so its self-loop (one edge
    /// per layer in `engine.py`) is not counted here.
    pub transitions: u64,
}

pub struct SweepResult<W> {
    /// Weight absorbed by the completed-path state (ACC).
    pub acc: W,
    /// Live frontier states after the final layer.
    pub states: FxHashMap<State, W>,
    pub stats: Stats,
}

/// Outcome of applying one edge decision to one state.
enum Succ {
    /// The walk closed into a full terminal-to-terminal path (ACC).
    Complete,
    To(State),
}

/// One layer of the sweep: a single edge decision at a single position.
enum Op {
    /// Horizontal edge between slots `i` and `i + 1`.
    Right { i: usize },
    /// Vertical edge below slot `c`, into a new vertex.
    Down { c: usize, new_is_term: bool },
    /// Last-row vertex leaves the frontier.
    Leave { c: usize },
}

/// Resolves one endpoint of a new edge, retiring the slot it consumed.
///
/// Returns the slot holding the far end of the fragment, or `None` when that
/// far end is a terminal.
fn absorb_endpoint(s: &mut State, pos: usize) -> Option<usize> {
    match s.get(pos) {
        F => Some(pos),
        T | E => {
            s.set(pos, D);
            None
        }
        code => {
            let m = partner_of(code).expect("non-settled, non-terminal code is a partner link");
            s.set(pos, D);
            Some(m)
        }
    }
}

fn try_take_right(st: &State, i: usize, j: usize, ncols: usize) -> Option<Succ> {
    let (a, b) = (st.get(i), st.get(j));
    if a == D || a == X || b == D || b == X {
        return None;
    }
    if partner_of(a) == Some(j) {
        return None; // would close a cycle
    }
    let mut s = *st;
    let ea = absorb_endpoint(&mut s, i);
    let eb = absorb_endpoint(&mut s, j);
    match (ea, eb) {
        (Some(pa), Some(pb)) => {
            s.set(pa, partner_code(pb));
            s.set(pb, partner_code(pa));
        }
        (Some(p), None) | (None, Some(p)) => s.set(p, E),
        (None, None) => {
            // Terminal meets terminal: a path only if nothing else dangles.
            return s
                .slots(ncols)
                .iter()
                .all(|&code| is_settled(code))
                .then_some(Succ::Complete);
        }
    }
    Some(Succ::To(s))
}

fn try_take_down(st: &State, c: usize, new_is_term: bool, ncols: usize) -> Option<Succ> {
    let a = st.get(c);
    if is_settled(a) {
        return None; // old vertex would leave with odd degree
    }
    let mut s = *st;
    let ea = absorb_endpoint(&mut s, c);
    if new_is_term {
        match ea {
            None => {
                s.set(c, D);
                return s
                    .slots(ncols)
                    .iter()
                    .enumerate()
                    .all(|(k, &code)| k == c || is_settled(code))
                    .then_some(Succ::Complete);
            }
            Some(p) => {
                s.set(p, E);
                s.set(c, D);
            }
        }
    } else {
        match ea {
            None => s.set(c, E),
            Some(m) => {
                s.set(m, partner_code(c));
                s.set(c, partner_code(m));
            }
        }
    }
    Some(Succ::To(s))
}

fn expand(op: &Op, st: &State, ncols: usize, out: &mut Vec<Succ>) {
    out.clear();
    match *op {
        Op::Right { i } => {
            out.push(Succ::To(*st)); // skip the edge
            if let Some(succ) = try_take_right(st, i, i + 1, ncols) {
                out.push(succ);
            }
        }
        Op::Down { c, new_is_term } => {
            if st.get(c) == F || st.get(c) == D {
                // Skip: the old vertex leaves the frontier cleanly.
                let mut s = *st;
                s.set(c, if new_is_term { T } else { F });
                out.push(Succ::To(s));
            }
            if let Some(succ) = try_take_down(st, c, new_is_term, ncols) {
                out.push(succ);
            }
        }
        Op::Leave { c } => {
            if st.get(c) == F || st.get(c) == D {
                let mut s = *st;
                s.set(c, X);
                out.push(Succ::To(s));
            }
        }
    }
}

/// Applies one layer: `cur` is consumed into `next`, which is then swapped in.
fn apply<W: Weight>(
    op: Op,
    ncols: usize,
    cur: &mut FxHashMap<State, W>,
    next: &mut FxHashMap<State, W>,
    acc: &mut W,
    stats: &mut Stats,
    buf: &mut Vec<Succ>,
) {
    next.clear();
    next.reserve(cur.len());
    for (st, w) in cur.iter() {
        expand(&op, st, ncols, buf);
        stats.transitions += buf.len() as u64;
        for succ in buf.iter() {
            match succ {
                Succ::Complete => acc.add_assign(w),
                Succ::To(ns) => next.entry(*ns).or_default().add_assign(w),
            }
        }
    }
    std::mem::swap(cur, next);
    stats.peak_states = stats.peak_states.max(cur.len());
}

pub fn sweep<W: Weight>(cfg: &SweepConfig) -> SweepResult<W> {
    sweep_with_hook(cfg, |_, _, _: &W| {})
}

/// [`sweep`] with a per-layer observer, for differential testing against the
/// compact engine. `hook(layer_index, states, acc)` runs before every layer and
/// once after the last one; it cannot affect the sweep.
pub fn sweep_with_hook<W: Weight>(
    cfg: &SweepConfig,
    mut hook: impl FnMut(usize, &FxHashMap<State, W>, &W),
) -> SweepResult<W> {
    let (nrows, ncols) = (cfg.nrows, cfg.ncols);
    assert!(ncols <= MAX_SLOTS, "frontier wider than MAX_SLOTS");

    let init_slots: Vec<u8> = (0..ncols)
        .map(|c| {
            if cfg.terminals.contains(&(0, c)) {
                T
            } else {
                F
            }
        })
        .collect();

    let mut cur: FxHashMap<State, W> = FxHashMap::default();
    cur.insert(State::new(&init_slots), W::one());
    let mut next: FxHashMap<State, W> = FxHashMap::default();
    let mut acc = W::default();
    let mut stats = Stats {
        peak_states: 1,
        transitions: 0,
    };
    let mut buf: Vec<Succ> = Vec::with_capacity(2);
    let mut layer = 0usize;

    for r in 0..nrows {
        for c in 0..ncols {
            if c + 1 < ncols && (r + 1 < nrows || cfg.last_row_rights) {
                hook(layer, &cur, &acc);
                layer += 1;
                apply(
                    Op::Right { i: c },
                    ncols,
                    &mut cur,
                    &mut next,
                    &mut acc,
                    &mut stats,
                    &mut buf,
                );
            }
            if r + 1 < nrows {
                let new_is_term = cfg.terminals.contains(&(r + 1, c));
                hook(layer, &cur, &acc);
                layer += 1;
                apply(
                    Op::Down { c, new_is_term },
                    ncols,
                    &mut cur,
                    &mut next,
                    &mut acc,
                    &mut stats,
                    &mut buf,
                );
            } else if !cfg.keep_last_row {
                hook(layer, &cur, &acc);
                layer += 1;
                apply(
                    Op::Leave { c },
                    ncols,
                    &mut cur,
                    &mut next,
                    &mut acc,
                    &mut stats,
                    &mut buf,
                );
            }
        }
    }
    hook(layer, &cur, &acc);

    SweepResult {
        acc,
        states: cur,
        stats,
    }
}

/// OEIS A007764: corner-to-corner self-avoiding paths on an `N x N` grid of
/// cells, i.e. `(N+1) x (N+1)` vertices.
pub fn count_paths<W: Weight>(n_cells: usize) -> W {
    sweep::<W>(&SweepConfig::corner_to_corner(n_cells)).acc
}

/// Sorted `state<TAB>weight` lines, with the ACC weight last. Matches the
/// reference dump emitted by the Python engine.
pub fn dump_states<W: Weight>(result: &SweepResult<W>, ncols: usize) -> Vec<String> {
    let mut lines: Vec<String> = result
        .states
        .iter()
        .map(|(st, w)| format!("{}\t{}", st.canonical(ncols), w))
        .collect();
    lines.sort();
    if result.acc != W::default() {
        lines.push(format!("ACC\t{}", result.acc));
    }
    lines
}
