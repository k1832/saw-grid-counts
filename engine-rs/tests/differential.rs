//! The M0b correctness gate.
//!
//! For every `N` up to 9 the two engines are run through the identical edge
//! order and compared **at every layer**, not just on the final answer: each
//! M0a layer is pushed through the projection map of [`engine_rs::project`],
//! weights are summed over the fibres of that (deliberately many-to-one) map,
//! and the resulting weight map must equal the compact engine's array exactly.
//!
//! Anything wrong with the encoding, the fibre structure, the blocked-marker
//! schedule or the transition rules shows up here at the first bad layer.

use rustc_hash::FxHashMap;

use engine_rs::state::{D, State};
use engine_rs::state2::Compact;
use engine_rs::{
    Epilogue, Op2, Problem, SweepConfig, TSlot, U256, Weight, layer_plan, project, state_space,
    sweep_with_hook, sweep2_with_hook,
};

/// The gate compares against the epilogue that mirrors `engine.py` exactly.
const GATE: Epilogue = Epilogue::Faithful;

/// Weight map of one layer, keyed by compact state.
type LayerMap = FxHashMap<Compact, U256>;

/// Slots allowed to hold M0a's `D` (degree 2, or a terminal with its one edge)
/// at the given layer: the blocked-candidate slot, and — once the far terminal
/// has entered the frontier — its own slot, whose status the code carries.
fn allowed_d(layer: &engine_rs::Layer, n: usize) -> Vec<usize> {
    let mut v = Vec::new();
    if let Some(p) = layer.bp_in {
        v.push(p);
    }
    if layer.t_in != TSlot::Absent {
        v.push(n - 1);
    }
    // A right edge at (c, c+1) leaves slot c interior while the marker has
    // already moved on to c+1; that `D` is provably equivalent to `F` for every
    // later op, so it is merged away rather than tracked.
    match layer.op {
        Op2::Down { c, .. } | Op2::Leave { c } => v.push(c),
        Op2::Right { .. } => {}
    }
    v
}

fn m0a_layers(n_cells: usize) -> (Vec<LayerMap>, Vec<U256>, U256) {
    let n = n_cells + 1;
    let plan = layer_plan(n, Problem::Saw, GATE);
    let mut maps = Vec::new();
    let mut accs = Vec::new();
    let res = sweep_with_hook::<U256>(&SweepConfig::corner_to_corner(n_cells), |k, states, acc| {
        let (bp, layer) = if k < plan.len() {
            (plan[k].bp_in, Some(&plan[k]))
        } else {
            (plan[k - 1].bp_out, None)
        };
        let mut map = LayerMap::default();
        for (st, w) in states {
            if let Some(layer) = layer {
                assert_mid_row_invariant(st, n, layer, k);
            }
            map.entry(project(st, n, bp)).or_default().add_assign(w, ());
        }
        maps.push(map);
        accs.push(*acc);
    });
    (maps, accs, res.acc)
}

fn assert_mid_row_invariant(st: &State, n: usize, layer: &engine_rs::Layer, k: usize) {
    let allowed = allowed_d(layer, n);
    for i in 0..n {
        if st.get(i) == D {
            assert!(
                allowed.contains(&i),
                "layer {k} ({:?}): D at slot {i} outside {allowed:?} in {}",
                layer.op,
                st.canonical(n)
            );
        }
    }
}

fn engine2_layers(n_cells: usize) -> (Vec<LayerMap>, Vec<U256>, U256) {
    let mut maps = Vec::new();
    let mut accs = Vec::new();
    let res = sweep2_with_hook::<U256>(n_cells, Problem::Saw, GATE, |_, ix, weights, acc| {
        let mut map = LayerMap::default();
        ix.for_each(|rank, st| {
            let w = weights[rank as usize];
            if w != U256::default() {
                map.insert(st, w);
            }
        });
        maps.push(map);
        accs.push(*acc);
    });
    (maps, accs, res.acc)
}

fn differential(n_cells: usize) {
    let n = n_cells + 1;
    let plan = layer_plan(n, Problem::Saw, GATE);
    let (m0, m0_acc, m0_total) = m0a_layers(n_cells);
    let (m1, m1_acc, m1_total) = engine2_layers(n_cells);

    assert_eq!(m0.len(), plan.len() + 1, "layer count, N = {n_cells}");
    assert_eq!(m0.len(), m1.len(), "layer counts differ, N = {n_cells}");

    for k in 0..m0.len() {
        assert_eq!(m0_acc[k], m1_acc[k], "N = {n_cells}, ACC after layer {k}");
        if m0[k] != m1[k] {
            let bp = if k < plan.len() {
                plan[k].bp_in
            } else {
                plan[k - 1].bp_out
            };
            let mut lines = Vec::new();
            let mut keys: Vec<&Compact> = m0[k].keys().chain(m1[k].keys()).collect();
            keys.sort_unstable();
            keys.dedup();
            for key in keys {
                let (a, b) = (m0[k].get(key), m1[k].get(key));
                if a != b {
                    lines.push(format!(
                        "  {}  m0a={:?} engine2={:?}",
                        key.render(n, bp),
                        a.map(|w| w.to_string()),
                        b.map(|w| w.to_string())
                    ));
                }
            }
            panic!(
                "N = {n_cells}, layer {k} of {} ({:?}, bp={bp:?}) differs:\n{}",
                plan.len(),
                if k < plan.len() {
                    format!("{:?}", plan[k].op)
                } else {
                    "final".to_string()
                },
                lines.join("\n")
            );
        }
    }
    assert_eq!(m0_total, m1_total, "final answer, N = {n_cells}");
}

#[test]
fn layer_by_layer_agreement_through_n9() {
    for n_cells in 1..=9 {
        differential(n_cells);
    }
}

// ---------------------------------------------------------------------------
// Deferred against Faithful, layer by layer over the prefix they share.
//
// `Faithful` is the mode the gate above anchors to `engine.py`; `Deferred` is
// the mode production runs. Until now the two were only tied together
// end-to-end (`a(1)..a(13)`, plus b-file residues to `a(18)`), which would not
// localise a divergence and would not notice one that cancels out. The plans
// are identical until the far terminal enters the frontier, and over that
// prefix the state families match slot for slot, so the arrays can be compared
// directly — through the state, not the rank, so a future change to either
// indexing shows up as a mismatch rather than as a silent reinterpretation.
// ---------------------------------------------------------------------------

fn same_layer(a: &engine_rs::Layer, b: &engine_rs::Layer) -> bool {
    a.op == b.op
        && a.bp_in == b.bp_in
        && a.bp_out == b.bp_out
        && a.h0_in == b.h0_in
        && a.h0_out == b.h0_out
        && a.t_in == b.t_in
        && a.t_out == b.t_out
}

/// Weight maps for hook indices `0..=upto`, keyed by state.
fn maps_up_to(n_cells: usize, mode: Epilogue, upto: usize) -> (Vec<LayerMap>, Vec<U256>) {
    let mut maps = Vec::new();
    let mut accs = Vec::new();
    sweep2_with_hook::<U256>(n_cells, Problem::Saw, mode, |k, ix, weights, acc| {
        if k > upto {
            return;
        }
        let mut map = LayerMap::default();
        ix.for_each(|rank, st| {
            let w = weights[rank as usize];
            if w != U256::default() {
                map.insert(st, w);
            }
        });
        maps.push(map);
        accs.push(*acc);
    });
    (maps, accs)
}

#[test]
fn epilogues_agree_over_their_shared_layer_prefix() {
    for n_cells in 1..=9usize {
        let n = n_cells + 1;
        let pf = layer_plan(n, Problem::Saw, Epilogue::Faithful);
        let pd = layer_plan(n, Problem::Saw, Epilogue::Deferred);
        let k = (0..pf.len().min(pd.len()))
            .find(|&k| !same_layer(&pf[k], &pd[k]))
            .expect("the plans must diverge once the far terminal appears");
        // The one layer that differs is the down edge into `t`: faithful marks
        // it a closed terminal (and jumps to the h0 = 2 family), deferred keeps
        // it an ordinary degree-capped vertex.
        assert_eq!(
            pf[k].op,
            Op2::Down {
                c: n - 1,
                term: true
            },
            "N = {n_cells}"
        );
        assert_eq!(
            pd[k].op,
            Op2::Down {
                c: n - 1,
                term: false
            },
            "N = {n_cells}"
        );
        assert_eq!(k + 1, (n - 1) * (2 * n - 1), "N = {n_cells}: prefix length");

        let (fm, fa) = maps_up_to(n_cells, Epilogue::Faithful, k);
        let (dm, da) = maps_up_to(n_cells, Epilogue::Deferred, k);
        assert_eq!(fm.len(), k + 1, "N = {n_cells}");
        assert_eq!(dm.len(), k + 1, "N = {n_cells}");
        for i in 0..=k {
            assert_eq!(fa[i], da[i], "N = {n_cells}, ACC before layer {i}");
            assert_eq!(
                fm[i], dm[i],
                "N = {n_cells}, layer {i} of {} ({:?}) differs between epilogues",
                k, pf[i].op
            );
        }
        assert!(
            !fm[k].is_empty(),
            "N = {n_cells}: the shared prefix is empty"
        );
    }
}

/// The projection merges M0a states, so the compact engine holds strictly fewer
/// live states — and never more than the Motzkin closed form.
#[test]
fn compact_live_states_are_bounded_by_the_closed_form() {
    for n_cells in 4..=9usize {
        let m0a = engine_rs::sweep::<U256>(&SweepConfig::corner_to_corner(n_cells))
            .stats
            .peak_states;
        let compact = engine_rs::sweep2::<U256>(n_cells, Problem::Saw, Epilogue::Deferred)
            .stats
            .peak_states;
        assert!(
            (compact as u128) <= state_space(Problem::Saw, n_cells),
            "N = {n_cells}: {compact} live states exceeds the closed form {}",
            state_space(Problem::Saw, n_cells)
        );
        assert!(compact < m0a, "N = {n_cells}: {compact} !< {m0a}");
    }
}
