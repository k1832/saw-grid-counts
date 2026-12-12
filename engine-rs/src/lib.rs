//! Frontier (mate-based) DP for corner-to-corner self-avoiding paths on a grid,
//! ported from the validated `engine.py` reference.
//!
//! Stage M0a ([`engine`], [`state`]): hash-map state store, exact and mod-p
//! weights.
//!
//! Stage M0b ([`engine2`], [`state2`], [`motzkin`], [`rank`]): Iwashita-style
//! compact nested code, minimal perfect hashing by half-split rank, and a flat
//! count array with no hash table in the hot loop. The two engines are held
//! together by a layer-by-layer differential test (`tests/differential.rs`).

pub mod engine;
pub mod engine2;
pub mod motzkin;
pub mod rank;
pub mod state;
pub mod state2;
pub mod weight;

pub use engine::{
    Stats, SweepConfig, SweepResult, count_paths, dump_states, sweep, sweep_with_hook,
};
pub use engine2::{
    Epilogue, Layer, Op2, ParConfig, Stats2, Sweep2Result, TSlot, Tables, count_paths2,
    count_paths2_par, layer_plan, state_space, sweep2, sweep2_par, sweep2_par_with_hook,
    sweep2_with_hook,
};
pub use rank::{HalfTables, Indexer};
pub use state::State;
pub use state2::{Compact, project};
pub use weight::{Mp61, P61, U256, Weight};
