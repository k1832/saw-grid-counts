//! The Hamiltonian problem variants: ground truth, cross-engine parity, and the
//! out-of-core path.
//!
//! Ground truth is OEIS b-files and nothing else (`CLAUDE.md` §6d): the
//! sequences' own entry data mixes exact and estimated terms. Both files carry
//! stray leading and trailing whitespace, hence the trim.
//!
//! Indexing, which is where both sequences trip people up:
//!
//! - `lit/b003763.txt` is indexed by `k`, the *half* of the vertices per side,
//!   so its entry `k` is this engine's `N = 2k - 1` cells;
//! - `lit/b121788.txt` is indexed by cells, i.e. by `N` directly — but it counts
//!   corner-to-corner paths of *maximum* length, which are Hamiltonian only at
//!   even `N`. See [`ham_paths_match_b121788_at_even_n_and_are_zero_at_odd_n`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use engine_rs::{
    Compact, Epilogue, Indexer, Mp61, P61, ParConfig, Problem, RunConfig, U256, Weight, m2disk,
    m3check::{Report, verify},
    state_space, sweep2, sweep2_par, sweep2_par_with_hook, sweep2_with_hook, sweep2_with_hook_ctx,
};

/// `lit/<name>` as `(index, decimal value)` pairs.
fn bfile(name: &str) -> Vec<(usize, String)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root above engine-rs")
        .join("lit")
        .join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .lines()
        .filter_map(|l| {
            let mut cols = l.split_whitespace();
            let index = cols.next()?.parse().ok()?;
            Some((index, cols.next()?.to_string()))
        })
        .collect()
}

fn bfile_value(name: &str, index: usize) -> String {
    bfile(name)
        .into_iter()
        .find(|(i, _)| *i == index)
        .unwrap_or_else(|| panic!("{name} has no entry {index}"))
        .1
}

/// The exact count, through the serial compact sweep.
fn exact(problem: Problem, n_cells: usize) -> String {
    sweep2::<U256>(n_cells, problem, Epilogue::Deferred)
        .acc
        .to_string()
}

/// A003763: Hamiltonian cycles on the `2k x 2k` vertex grid, i.e. `N = 2k - 1`.
#[test]
fn ham_cycles_match_b003763() {
    for k in 1..=7usize {
        let n_cells = 2 * k - 1;
        assert_eq!(
            exact(Problem::HamCycle, n_cells),
            bfile_value("b003763.txt", k),
            "A003763({k}), i.e. N = {n_cells} cells"
        );
    }
}

/// An odd number of vertices per side admits no Hamiltonian cycle: the grid is
/// bipartite with an odd total, so the two colour classes differ in size and no
/// cycle can alternate all the way round.
#[test]
fn ham_cycles_are_zero_for_an_odd_number_of_vertices_per_side() {
    for n_cells in [2usize, 4, 6, 8] {
        assert_eq!(
            exact(Problem::HamCycle, n_cells),
            "0",
            "N = {n_cells} cells is a {}x{} vertex grid",
            n_cells + 1,
            n_cells + 1
        );
    }
}

/// A121788 counts corner-to-corner paths of **maximum** length, not Hamiltonian
/// ones. The two coincide only when the number of vertices per side is odd, i.e.
/// at even `N`, and there this engine reproduces the b-file exactly.
///
/// At odd `N` no Hamiltonian corner-to-corner path exists — both corners take
/// the same colour of the bipartition while the grid holds an even number of
/// vertices, so a path through all of them would have to end on the other colour
/// — and the b-file's entry is a strictly larger count of paths one vertex
/// short. Both halves are asserted, because `notes/hamiltonian-side-quests.md`
/// §1 lists A121788 as a Hamiltonian count and it is one only at even `N`.
#[test]
fn ham_paths_match_b121788_at_even_n_and_are_zero_at_odd_n() {
    for n_cells in 1..=13usize {
        let got = exact(Problem::HamPath, n_cells);
        let listed = bfile_value("b121788.txt", n_cells);
        if n_cells.is_multiple_of(2) {
            assert_eq!(got, listed, "A121788({n_cells})");
        } else {
            assert_eq!(got, "0", "N = {n_cells}: parity forbids a Hamiltonian path");
            assert_ne!(
                listed, "0",
                "A121788({n_cells}) should be a non-zero longest-path count"
            );
        }
    }
}

/// One 61-bit residue against `lit/b003763.txt`, which is how a record run is
/// checked: the exact test above stops at `N = 13`, and these are the sizes the
/// record planning quotes (`README.md`, "Problem variants").
fn ham_cycle_residue_matches_b003763(k: usize) {
    let n_cells = 2 * k - 1;
    let cfg = ParConfig {
        in_place: true,
        ..ParConfig::default()
    };
    let got = sweep2_par::<Mp61>(n_cells, Problem::HamCycle, Epilogue::Deferred, cfg).acc;
    let want = U256::from_dec_str(&bfile_value("b003763.txt", k))
        .expect("decimal b-file entry")
        .rem_small(P61);
    assert_eq!(
        got.value(),
        want,
        "A003763({k}) mod 2^61-1, i.e. N = {n_cells} cells"
    );
}

/// `N = 17`: an 18x18 vertex grid, 8.9e6 array slots, a few seconds.
#[test]
fn ham_cycles_match_b003763_at_n17_mod_p61() {
    ham_cycle_residue_matches_b003763(9);
}

/// `N = 19`: a 20x20 vertex grid, 6.9e7 slots. Kept out of the default suite at
/// ~40 s and 1.4 GiB; `tools/regate.sh --long` runs it.
#[test]
#[ignore = "slow: N = 19 is ~40 s and 1.4 GiB"]
fn ham_cycles_match_b003763_at_n19_mod_p61() {
    ham_cycle_residue_matches_b003763(10);
}

/// One 61-bit residue against `lit/b121788.txt`, mirroring
/// `ham_cycle_residue_matches_b003763` above: only even `N` is Hamiltonian
/// (see the module doc), so both new tests use even `N`.
fn ham_path_residue_matches_b121788(n_cells: usize) {
    let cfg = ParConfig {
        in_place: true,
        ..ParConfig::default()
    };
    let got = sweep2_par::<Mp61>(n_cells, Problem::HamPath, Epilogue::Deferred, cfg).acc;
    let want = U256::from_dec_str(&bfile_value("b121788.txt", n_cells))
        .expect("decimal b-file entry")
        .rem_small(P61);
    assert_eq!(got.value(), want, "A121788({n_cells}) mod 2^61-1");
}

/// `N = 14`: a 15x15 vertex grid, ~1 s.
#[test]
fn ham_paths_match_b121788_at_n14_mod_p61() {
    ham_path_residue_matches_b121788(14);
}

/// `N = 16`: a 17x17 vertex grid, ~6 s: under the ignore threshold, so kept
/// in the default suite.
#[test]
fn ham_paths_match_b121788_at_n16_mod_p61() {
    ham_path_residue_matches_b121788(16);
}

/// Parity with `tools/ham_reference.py`, an independent plug DP that tracks
/// vertex degrees explicitly rather than through mate codes — the second
/// implementation `CLAUDE.md` §8 asks for before a value is trusted.
///
/// Its `w` is vertices per side, so `N = w - 1`, and its `corner` variant is
/// [`Problem::HamPath`].
#[test]
fn matches_the_python_plug_dp() {
    let tool = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tools")
        .join("ham_reference.py");
    let out = Command::new("python3")
        .arg(&tool)
        .args(["cycle,corner", "10"])
        .output()
        .unwrap_or_else(|e| panic!("running {}: {e}", tool.display()));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).expect("utf-8 output");

    let mut problem: Option<Problem> = None;
    let mut checked = 0usize;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("=== ") {
            problem = match rest.trim_end_matches("===").trim() {
                "cycle" => Some(Problem::HamCycle),
                "corner" => Some(Problem::HamPath),
                other => panic!("unexpected variant {other:?}"),
            };
            continue;
        }
        let mut cols = line.split_whitespace();
        // The header row's first column is "w", which is not a number.
        let (Some(Ok(w)), Some(answer), Some(problem)) =
            (cols.next().map(str::parse::<usize>), cols.next(), problem)
        else {
            continue;
        };
        if !(4..=10).contains(&w) {
            continue;
        }
        assert_eq!(
            exact(problem, w - 1),
            answer,
            "{problem:?} on {w}x{w} vertices"
        );
        checked += 1;
    }
    assert_eq!(checked, 14, "7 widths each for cycles and corner paths");
}

/// The count array's size, and the reachable population inside it, pinned per
/// problem.
///
/// `peak_slots` is the closed form of `(problem, N)` — the free integrity check
/// on the encoding that `CLAUDE.md` §4 rests on — and `peak_states` is what
/// actually gets visited, which for the Hamiltonian problems is a small fraction
/// of the array. Exact arithmetic, so `peak_states` is a property of the problem
/// and not of a modulus that some true count happened to divide.
#[test]
fn the_state_count_table() {
    // (problem, N, array slots, peak live states)
    let table = [
        (Problem::HamCycle, 1usize, 3u128, 2usize),
        (Problem::HamCycle, 3, 13, 8),
        (Problem::HamCycle, 5, 72, 40),
        (Problem::HamCycle, 7, 450, 228),
        (Problem::HamCycle, 9, 3023, 1414),
        (Problem::HamCycle, 11, 21309, 9296),
        (Problem::HamCycle, 13, 155469, 63774),
        (Problem::HamPath, 2, 7, 5),
        (Problem::HamPath, 4, 42, 26),
        (Problem::HamPath, 6, 272, 150),
        (Problem::HamPath, 8, 1865, 935),
        (Problem::HamPath, 10, 13323, 6163),
        (Problem::HamPath, 12, 98123, 42345),
    ];
    for (problem, n_cells, slots, live) in table {
        let res = sweep2::<U256>(n_cells, problem, Epilogue::Deferred);
        assert_eq!(
            state_space(problem, n_cells),
            slots,
            "{problem:?} closed form at N = {n_cells}"
        );
        assert_eq!(
            res.stats.peak_slots as u128, slots,
            "{problem:?} array at N = {n_cells}"
        );
        assert_eq!(
            res.stats.peak_states, live,
            "{problem:?} live states at N = {n_cells}"
        );
    }
}

/// The `g`-code partition is an optimisation and nothing else for the new
/// problems too: every layer's whole array must come out bit-identical to the
/// serial sweep, double-buffered and in place alike.
#[test]
fn parallel_layers_match_the_serial_sweep() {
    let base = ParConfig {
        threads: 4,
        prefix_bits: 8,
        min_slots: 1,
        in_place: false,
    };
    for problem in [Problem::HamPath, Problem::HamCycle] {
        for n_cells in 6..=10usize {
            let mut want: Vec<Vec<u64>> = Vec::new();
            let serial =
                sweep2_with_hook::<Mp61>(n_cells, problem, Epilogue::Deferred, |_, _, w, _| {
                    want.push(w.iter().map(|x| x.value()).collect());
                });
            for in_place in [false, true] {
                let mut got: Vec<Vec<u64>> = Vec::new();
                let par = sweep2_par_with_hook::<Mp61>(
                    n_cells,
                    problem,
                    Epilogue::Deferred,
                    ParConfig { in_place, ..base },
                    |_, _, w, _| {
                        got.push(w.iter().map(|x| x.value()).collect());
                    },
                );
                assert_eq!(got, want, "{problem:?}, N = {n_cells}, in place {in_place}");
                assert_eq!(par.acc, serial.acc, "{problem:?}, N = {n_cells}");
                assert_eq!(par.stats.transitions, serial.stats.transitions);
                assert_eq!(par.stats.peak_states, serial.stats.peak_states);
                assert_eq!(par.stats.peak_slots, serial.stats.peak_slots);
            }
        }
    }
}

/// A run directory that removes itself.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("hamiltonian-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn dense_population<W: Weight>(ix: &Indexer, w: &[W]) -> BTreeMap<Compact, W> {
    let zero = W::default();
    let mut out = BTreeMap::new();
    ix.for_each(|rank, st| {
        let v = &w[rank as usize];
        if *v != zero {
            out.insert(st, v.clone());
        }
    });
    out
}

/// The in-RAM sweep's answer and final population, as the disk engine must
/// reproduce them.
fn reference<W: Weight + Send + Sync>(
    n_cells: usize,
    problem: Problem,
    ctx: W::Ctx,
) -> (W, BTreeMap<Compact, W>) {
    let mut population = BTreeMap::new();
    let plan_len = 2 * (n_cells + 1) * n_cells;
    let res = sweep2_with_hook_ctx::<W>(
        n_cells,
        problem,
        Epilogue::Deferred,
        ctx,
        |k, ix: &Indexer, w: &[W], _| {
            if k == plan_len {
                population = dense_population(ix, w);
            }
        },
    );
    (res.acc, population)
}

/// The out-of-core engine on the new problems: same answer, same final array,
/// and a manifest that records which problem it was — checked by running the
/// M3 verifier over the run directory rather than by reading the file by hand.
///
/// Small `N` on purpose: these are a few hundred kilobytes of array and tens of
/// megabytes of writes, which is what a test may spend on a consumer SSD.
#[test]
fn the_out_of_core_engine_matches_the_serial_sweep() {
    let mut max_units = 0u64;
    for problem in [Problem::HamPath, Problem::HamCycle] {
        for n_cells in 10..=12usize {
            let (want, want_pop) = reference::<Mp61>(n_cells, problem, ());
            let dir = Scratch::new(&format!("{}-{n_cells}", problem.tag()));
            let mut cfg = RunConfig::new(n_cells, dir.0.clone());
            cfg.problem = problem;
            cfg.split = n_cells.div_ceil(2);
            // Small enough to cut a phase into several units, so the schedule's
            // unit-closure asserts are actually exercised.
            cfg.ram_cap = 1 << 18;
            cfg.keep = true;
            // Every unit recomputed and compared: cheap at this size, and it
            // gives the verifier's audit-sample check something to redraw.
            cfg.audit_rate = 1.0;
            let out = m2disk::run::<Mp61>(&cfg, ());
            max_units = max_units.max(out.units);
            assert_eq!(
                out.answer.expect("finished run"),
                want,
                "{problem:?}, N = {n_cells}"
            );
            assert_eq!(
                m2disk::final_population::<Mp61>(&cfg, ()),
                want_pop,
                "{problem:?} final array, N = {n_cells}"
            );

            let text = std::fs::read_to_string(dir.0.join("manifest.txt")).expect("manifest");
            assert!(
                text.contains(&format!("problem={}", problem.tag())),
                "{problem:?}: the manifest does not record the problem"
            );
            let mut rep = Report::new();
            let code = verify(&dir.0, None, true, &mut rep);
            assert_eq!(
                code,
                0,
                "{problem:?}, N = {n_cells}: {:?}",
                rep.checks
                    .iter()
                    .filter(|c| !c.ok)
                    .map(|c| format!("{}: {}", c.name, c.detail))
                    .collect::<Vec<_>>()
            );
            assert!(
                rep.header
                    .iter()
                    .any(|(k, v)| k == "problem" && v.starts_with(problem.tag())),
                "{problem:?}: the verifier does not display the problem: {:?}",
                rep.header
            );
        }
    }
    // One unit per phase would leave the paired-bucket schedule untested: the
    // unit-closure asserts only fire when a unit is a proper part of the array.
    assert!(
        max_units > 2 * 13,
        "--ram-cap left every phase a single unit ({max_units} units in the \
         largest run of 26 phases)"
    );
}

/// Rewrites a manifest with every `problem=` field removed and the `mac` chain
/// recomputed, which is exactly what one written before the problem variants
/// existed looks like.
fn strip_problem_line(path: &Path) {
    let text = std::fs::read_to_string(path).expect("manifest");
    let mut rebuilt = String::new();
    let mut mac = *blake3::Hasher::new()
        .update(engine_rs::manifest::MAGIC.as_bytes())
        .finalize()
        .as_bytes();
    for (i, line) in text.lines().enumerate() {
        if i == 0 {
            rebuilt.push_str(line);
            rebuilt.push('\n');
            continue;
        }
        let body = line.rsplit_once(" mac=").expect("mac").0;
        let body: String = body
            .split(' ')
            .filter(|t| !t.starts_with("problem="))
            .collect::<Vec<_>>()
            .join(" ");
        let mut h = blake3::Hasher::new();
        h.update(&mac);
        h.update(body.as_bytes());
        mac = *h.finalize().as_bytes();
        rebuilt.push_str(&format!(
            "{body} mac={}\n",
            mac.iter().map(|b| format!("{b:02x}")).collect::<String>()
        ));
    }
    assert!(!rebuilt.contains("problem="));
    std::fs::write(path, rebuilt).expect("rewrite manifest");
}

/// A resume must not be able to change the problem out from under a run.
///
/// The array files hold one problem's state family, so continuing as another
/// reads them through the wrong index and finishes with a confident wrong
/// answer — and `m3verify` would attest it, because the manifest describes the
/// run and not the flag the resume was given. The third leg is the point of the
/// "before any array byte" wording: the refusal costs nothing, and the same
/// directory still resumes correctly afterwards.
#[test]
fn a_resume_that_changes_the_problem_is_refused() {
    let dir = Scratch::new("resume-problem");
    let mut cfg = RunConfig::new(10, dir.0.clone());
    cfg.problem = Problem::HamPath;
    cfg.split = 5;
    cfg.ram_cap = 1 << 18;
    cfg.stop_after = Some(10);
    let stopped = m2disk::run::<Mp61>(&cfg, ());
    assert_eq!(stopped.phases_done, 10);
    assert!(stopped.answer.is_none(), "the run was meant to stop short");

    cfg.stop_after = None;
    cfg.resume = true;
    let mut as_saw = cfg.clone();
    as_saw.problem = Problem::Saw;
    let why = std::panic::catch_unwind(move || {
        m2disk::run::<Mp61>(&as_saw, ());
    })
    .expect_err("a resume under the default problem was accepted")
    .downcast::<String>()
    .expect("panic payload");
    assert!(
        why.contains("is a `hampath` run") && why.contains("--problem saw"),
        "the resume died of something other than the problem mismatch: {why}"
    );

    let out = m2disk::run::<Mp61>(&cfg, ());
    assert_eq!(
        out.answer.expect("finished run"),
        sweep2::<Mp61>(10, Problem::HamPath, Epilogue::Deferred).acc,
        "the refused resume left the directory unusable"
    );
}

/// The manifest is cross-checked as well as the checkpoint. They are two records
/// of the same fact, and only one of them is what a verifier ever reads, so a
/// directory whose two records disagree is not something to continue into.
#[test]
fn a_resume_whose_manifest_disagrees_with_the_checkpoint_is_refused() {
    let dir = Scratch::new("resume-manifest");
    let mut cfg = RunConfig::new(9, dir.0.clone());
    cfg.problem = Problem::HamCycle;
    cfg.split = 4;
    cfg.ram_cap = 1 << 18;
    cfg.stop_after = Some(6);
    m2disk::run::<Mp61>(&cfg, ());

    // The checkpoint still says `hamcycle`; the manifest no longer does, which
    // is how one restored from the wrong directory would read.
    strip_problem_line(&dir.0.join("manifest.txt"));

    cfg.stop_after = None;
    cfg.resume = true;
    let why = std::panic::catch_unwind(move || {
        m2disk::run::<Mp61>(&cfg, ());
    })
    .expect_err("a resume onto a disagreeing manifest was accepted")
    .downcast::<String>()
    .expect("panic payload");
    assert!(
        why.contains("records a `saw` run"),
        "the resume died of something other than the manifest mismatch: {why}"
    );
}

/// A manifest written before the problem variants existed carries no `problem=`
/// line, and must still verify as the `saw` run it was.
#[test]
fn a_manifest_without_a_problem_line_reads_as_saw() {
    let dir = Scratch::new("legacy-saw");
    let mut cfg = RunConfig::new(9, dir.0.clone());
    cfg.split = 4;
    cfg.ram_cap = 1 << 16;
    cfg.keep = true;
    let out = m2disk::run::<Mp61>(&cfg, ());
    assert_eq!(
        out.answer.expect("finished run"),
        engine_rs::count_paths2::<Mp61>(9)
    );

    strip_problem_line(&dir.0.join("manifest.txt"));

    let mut rep = Report::new();
    let code = verify(&dir.0, None, true, &mut rep);
    assert_eq!(
        code,
        0,
        "{:?}",
        rep.checks
            .iter()
            .filter(|c| !c.ok)
            .map(|c| format!("{}: {}", c.name, c.detail))
            .collect::<Vec<_>>()
    );
    assert!(
        rep.header
            .iter()
            .any(|(k, v)| k == "problem" && v.starts_with("saw")),
        "{:?}",
        rep.header
    );
}
