//! Milestone M3, component 5: the verifier side.
//!
//! Reads a run directory and answers one question — *is this run's own record
//! internally consistent, and does it describe the artifacts that are actually
//! there?* — in seconds rather than in the hours the run took.
//!
//! The checks themselves are [`engine_rs::m3check`], which is where their unit
//! tests are; this file is the command line around them.
//!
//! Usage: `m3verify --dir PATH [--residues FILE] [--no-array]`

use std::path::PathBuf;
use std::time::Instant;

use engine_rs::m3check::{Report, verify};

fn main() {
    let mut dir: Option<PathBuf> = None;
    let mut residues: Option<PathBuf> = None;
    let mut check_array = true;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .unwrap_or_else(|| panic!("{name} needs a value"))
        };
        match arg.as_str() {
            "--dir" => dir = Some(value("--dir").into()),
            "--residues" => residues = Some(value("--residues").into()),
            "--no-array" => check_array = false,
            other if dir.is_none() => dir = Some(other.into()),
            other => {
                eprintln!("m3verify verifies one run directory; {other:?} is a second");
                std::process::exit(1);
            }
        }
    }
    let dir = dir.unwrap_or_else(|| {
        eprintln!("usage: m3verify --dir PATH [--residues FILE] [--no-array]");
        std::process::exit(1);
    });

    let t0 = Instant::now();
    let mut rep = Report::new();
    let code = verify(&dir, residues.as_deref(), check_array, &mut rep);
    let secs = t0.elapsed().as_secs_f64();

    for (name, value) in &rep.header {
        println!("{name:<16} {value}");
    }
    println!();
    println!("{:-<74}", "");
    for c in &rep.checks {
        println!("[{}] {:<28} {}", Report::marker(c), c.name, c.detail);
    }
    println!("{:-<74}", "");
    println!(
        "{} checks, {} failed, {} warned, {secs:.2} s",
        rep.checks.len(),
        rep.failed(),
        rep.warned()
    );
    println!("{}", rep.verdict());
    std::process::exit(code);
}
