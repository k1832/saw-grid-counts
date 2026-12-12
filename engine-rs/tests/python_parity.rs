//! Full state-map parity against the Python reference engine.
//!
//! Fixtures under `tests/fixtures/` were produced by `engine.py`'s `sweep()`
//! and serialised as sorted `state<TAB>weight` lines with ACC last. Comparing
//! whole maps (not just the final answer) catches transition-rule drift that a
//! single aggregate count would hide.

use engine_rs::{SweepConfig, U256, dump_states, sweep};

fn check(fixture: &str, cfg: SweepConfig) {
    let path = format!("{}/tests/fixtures/{fixture}", env!("CARGO_MANIFEST_DIR"));
    let expected = std::fs::read_to_string(&path).expect("fixture readable");
    let expected: Vec<&str> = expected.lines().collect();

    let res = sweep::<U256>(&cfg);
    let got = dump_states(&res, cfg.ncols);

    assert_eq!(got.len(), expected.len(), "{fixture}: state count");
    for (i, (g, e)) in got.iter().zip(expected.iter()).enumerate() {
        assert_eq!(g, e, "{fixture}: line {i}");
    }
}

#[test]
fn parity_3x5_open_last_row_no_last_row_rights() {
    check(
        "py_states_3x5.txt",
        SweepConfig {
            nrows: 3,
            ncols: 5,
            terminals: vec![(0, 0)],
            keep_last_row: true,
            last_row_rights: false,
        },
    );
}

#[test]
fn parity_4x5_two_terminals() {
    check(
        "py_states_4x5.txt",
        SweepConfig {
            nrows: 4,
            ncols: 5,
            terminals: vec![(0, 0), (3, 4)],
            keep_last_row: true,
            last_row_rights: true,
        },
    );
}

#[test]
fn parity_5x5_with_completed_paths() {
    check(
        "py_states_5x5.txt",
        SweepConfig {
            nrows: 5,
            ncols: 5,
            terminals: vec![(0, 0), (4, 4)],
            keep_last_row: true,
            last_row_rights: true,
        },
    );
}
