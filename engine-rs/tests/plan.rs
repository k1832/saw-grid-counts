//! `m2run --plan` against the run it predicts (`src/m2disk.rs`).
//!
//! The claim under test is that the dry run cannot drift from the real one: the
//! unit widths and the array size `--plan` prints are the ones the sweep then
//! records in its `start` line, and the bytes it predicts are the bytes the run
//! ledgers. Both paths go through `m2disk::unit_plan`, so this is a gate on
//! that staying true of the printed report as well.

use std::path::PathBuf;
use std::process::Command;

use engine_rs::{Mp32, Prime32, RunConfig, m2disk};

const N_CELLS: usize = 12;
const SPLIT: usize = 5;
/// Small enough that both unit axes really are cut (`dim = 256`, `np = 32`),
/// which is what makes the widths worth comparing at all.
const RAM_CAP: &str = "256K";

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("m2plan-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// `key=value` field of the run log's `start` line.
fn start_field<'a>(start: &'a str, key: &str) -> &'a str {
    let want = format!("{key}=");
    start
        .split_whitespace()
        .find_map(|f| f.strip_prefix(&want))
        .unwrap_or_else(|| panic!("no {key}= in {start:?}"))
}

/// Whitespace token `index` of the plan's `label` line.
fn plan_field<'a>(plan: &'a str, label: &str, index: usize) -> &'a str {
    let line = plan
        .lines()
        .find(|l| l.starts_with(label))
        .unwrap_or_else(|| panic!("no {label:?} line in:\n{plan}"));
    line.split_whitespace()
        .nth(index)
        .unwrap_or_else(|| panic!("no token {index} in {line:?}"))
}

#[test]
fn plan_matches_the_start_line_of_a_real_run() {
    let dir = scratch("run");
    let mut cfg = RunConfig::new(N_CELLS, dir.clone());
    cfg.split = SPLIT;
    cfg.ram_cap = 256 << 10;
    let out = m2disk::run::<Mp32>(&cfg, Prime32::from_schedule(0));
    assert!(out.answer.is_some(), "the reference run has to finish");
    let log = std::fs::read_to_string(dir.join("run.log")).expect("run.log");
    let start = log
        .lines()
        .find(|l| l.contains("start N="))
        .expect("start line");

    // The plan's directory is one that does not exist and must not come to.
    let plan_dir = scratch("plan");
    let got = Command::new(env!("CARGO_BIN_EXE_m2run"))
        .args(["--plan", "--dir"])
        .arg(&plan_dir)
        .args(["--split", &SPLIT.to_string(), "--ram-cap", RAM_CAP])
        .args(["--weight", "mp32", &N_CELLS.to_string()])
        .output()
        .expect("run m2run --plan");
    assert!(got.status.success(), "--plan exited {:?}", got.status);
    let plan = String::from_utf8(got.stdout).expect("plan output is text");
    assert!(!plan_dir.exists(), "--plan created {}", plan_dir.display());

    assert_eq!(
        plan_field(&plan, "unit shape", 2),
        start_field(start, "suffix-unit"),
        "suffix unit width\nplan:\n{plan}\nstart: {start}"
    );
    assert_eq!(
        plan_field(&plan, "unit shape", 6),
        start_field(start, "prefix-unit"),
        "prefix unit width\nplan:\n{plan}\nstart: {start}"
    );
    assert_eq!(
        plan_field(&plan, "array slots", 2),
        start_field(start, "slots"),
        "array size\nplan:\n{plan}\nstart: {start}"
    );
    assert_eq!(
        plan_field(&plan, "bp array slots", 3),
        start_field(start, "bp-slots"),
        "blocked-family array size"
    );
    // The plan quotes the manifest's closed form; the run ledgers what it
    // actually wrote, and `m3verify` insists the two agree. So they must here.
    assert_eq!(
        plan_field(&plan, "bytes written", 2),
        out.bytes_written.to_string(),
        "bytes written a pass"
    );
    assert_eq!(
        plan_field(&plan, "phases", 1),
        out.phases_done.to_string(),
        "phases"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
