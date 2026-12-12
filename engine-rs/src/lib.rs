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

pub mod chunkidx;
pub mod engine;
pub mod engine2;
pub mod m2disk;
pub mod m2proto;
pub mod m3check;
pub mod manifest;
pub mod motzkin;
pub mod rank;
pub mod rns;
pub mod state;
pub mod state2;
pub mod weight;

pub use chunkidx::{ChunkTables, Layout};
pub use engine::{
    Stats, SweepConfig, SweepResult, count_paths, count_paths_ctx, dump_states, sweep, sweep_ctx,
    sweep_with_hook, sweep_with_hook_ctx,
};
pub use engine2::{
    Epilogue, Layer, MAX_SUCC, Op2, ParConfig, Problem, Stats2, Succ2, Sweep2Result, TSlot, Tables,
    count_paths2, count_paths2_ctx, count_paths2_par, count_paths2_par_ctx, deferred_target,
    expand2, expand2_into, group_input_sizes, initial_state, is_identity_layer, layer_plan,
    state_space, sweep2, sweep2_ctx, sweep2_par, sweep2_par_ctx, sweep2_par_with_hook,
    sweep2_par_with_hook_ctx, sweep2_with_hook, sweep2_with_hook_ctx,
};
pub use m2disk::{
    DEFAULT_AUDIT_RATE, DEFAULT_AUDIT_SEED, DEFAULT_IO_THREADS, DiskWeight, Fault, RunConfig,
    RunOutcome, RunPlan, Unit as DiskUnit, array_file_digest,
};
pub use m2proto::{
    Keys, Loaded, PhaseA, ProtoResult, ProtoStats, Store, Unit, UnitSizes, phase_cut, prefix_key,
    row_spans, run_split, run_split_unpaired, run_split_with_hook, suffix_key, unit_sizes,
};
pub use manifest::ManifestWriter;
pub use rank::{HalfTables, Indexer};
pub use rns::{Big, Residue, RnsSet, Verdict};
pub use state::State;
pub use state2::{Compact, project};
pub use weight::{
    LANE_LIMIT, Mp32, Mp61, P61, Packed2, Prime32, PrimePair, U256, Weight, prime_schedule,
};
