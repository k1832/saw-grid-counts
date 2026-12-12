//! Frontier (mate-based) DP for corner-to-corner self-avoiding paths on a grid,
//! ported from the validated `engine.py` reference.
//!
//! Stage M0a: hash-map state store, exact and mod-p weights. Implicit rank /
//! unrank indexing and diagonal symmetry come later; the fixed-width per-slot
//! code layout in [`state`] is chosen so those can drop in unchanged.

pub mod engine;
pub mod state;
pub mod weight;

pub use engine::{Stats, SweepConfig, SweepResult, count_paths, dump_states, sweep};
pub use state::State;
pub use weight::{Mp61, P61, U256, Weight};
