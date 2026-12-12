//! Milestone M3, component 3: check a redundant residue set, and locate a
//! single faulty residue.
//!
//! `CLAUDE.md` §5 requires at least two redundant CRT primes on every big run.
//! This is what that redundancy is *for*: with `k` residues of which any
//! `k - 2` determine the value, one wrong residue is not merely detectable but
//! attributable, and the value comes back anyway.
//!
//! The tool **assumes** the two spare primes are really spare — that the value
//! is inside the range `R` of the `k - 2` smallest. That hypothesis cannot be
//! checked from the residues (`engine_rs::rns`, "V < R is a hypothesis"): an
//! under-provisioned clean set is indistinguishable from a single fault. So the
//! range and the reconstruction's size are printed with every verdict, and a
//! thin margin between them is called out.
//!
//! Usage:
//!
//! ```text
//! rnscheck FILE [--value DECIMAL]   check a residue file, and optionally
//!                                   compare the reconstruction with a known
//!                                   value (e.g. a b-file entry)
//! rnscheck --emit DECIMAL --count K [--label TEXT]
//!                                   print the residue file a known value has
//!                                   under the first K schedule primes
//! ```
//!
//! File format: `#` starts a comment, blank lines are ignored, and every other
//! line is `<prime> <residue> [label]`.
//!
//! Exit status: `0` consistent, `2` a single located fault, `3` not
//! attributable to one residue, `1` a malformed input.

use engine_rs::rns::{self, Big, Verdict};

fn usage() -> ! {
    eprintln!(
        "usage: rnscheck FILE [--value DECIMAL]\n       \
         rnscheck --emit DECIMAL --count K [--label TEXT]"
    );
    std::process::exit(1);
}

fn main() {
    let mut file: Option<String> = None;
    let mut expect: Option<String> = None;
    let mut emit: Option<String> = None;
    let mut count = 21usize;
    let mut label = String::new();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .unwrap_or_else(|| panic!("{name} needs a value"))
        };
        match arg.as_str() {
            "--value" => expect = Some(value("--value")),
            "--emit" => emit = Some(value("--emit")),
            "--count" => count = value("--count").parse().expect("--count"),
            "--label" => label = value("--label"),
            "-h" | "--help" => usage(),
            other if other.starts_with('-') => usage(),
            other => file = Some(other.to_string()),
        }
    }

    if let Some(dec) = emit {
        let v = Big::from_dec_str(&dec).unwrap_or_else(|| {
            eprintln!("--emit needs a decimal integer");
            std::process::exit(1);
        });
        println!("# {} residues of a {}-digit value", count, v.digits());
        for r in rns::residues_of(&v, count).residues {
            println!("{} {} {label}", r.prime, r.value);
        }
        return;
    }

    let path = file.unwrap_or_else(|| usage());
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(1);
    });
    let set = rns::parse_residue_file(&text).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(1);
    });
    let verdict = set.check().unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(1);
    });

    let k = set.residues.len();
    let range = set.range();
    // "2 redundant" is the assumption this tool runs on, not a measurement: it
    // is `CLAUDE.md` §5's provisioning rule, which the caller has to have
    // applied when choosing the primes. Printing it as a fact would be the tool
    // vouching for the one thing it cannot check.
    println!("residues        {k} (assuming 2 of them are redundant, per CLAUDE.md §5)");
    println!(
        "range R         {} digits ({} bits), the product of the {} smallest primes",
        range.digits(),
        range.bits(),
        k - 2
    );

    let code = match &verdict {
        Verdict::Consistent { value } => {
            println!("verdict         CONSISTENT");
            println!("value           {value}");
            println!("digits          {}", value.digits());
            margin(&range, value);
            check_expected(&expect, value)
        }
        Verdict::Located {
            index,
            prime,
            found,
            expected,
            value,
        } => {
            let r = &set.residues[*index];
            println!("verdict         SINGLE FAULT LOCATED");
            println!(
                "faulty residue  index {index}, prime {prime}{}",
                if r.label.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", r.label)
                }
            );
            println!("  recorded      {found}");
            println!("  should be     {expected}");
            println!("value           {value}   (reconstructed without index {index})");
            println!("digits          {}", value.digits());
            margin(&range, value);
            // The verdict is conditional on the value being inside R, and that
            // condition is the caller's provisioning, not something these
            // residues establish.
            println!(
                "conditional on  the value being below R. A clean set whose value is \
                 at or above R\n                produces this same verdict; the \
                 residues cannot tell the two apart."
            );
            // A located fault is exit 2; a located fault whose *correction*
            // still disagrees with a known value is worse than that, and a
            // script keying on the status must be able to tell them apart.
            if check_expected(&expect, value) == 0 {
                2
            } else {
                3
            }
        }
        Verdict::Unattributable { candidates, reason } => {
            println!("verdict         NOT ATTRIBUTABLE");
            println!("reason          {reason}");
            println!("candidates      {candidates:?}");
            3
        }
    };
    std::process::exit(code);
}

/// How much room is left between the reconstruction and the range every
/// verdict is conditional on.
///
/// Under one 31-bit lane of headroom, a value one prime bigger than this one —
/// the next term of the sequence, say — would fall outside the hypothesis and
/// be reported as a fault rather than as under-provisioning.
fn margin(range: &Big, value: &Big) {
    let (rb, vb) = (range.bits(), value.bits());
    println!("value bits      {vb} against R's {rb} bits");
    if vb + 31 > rb {
        println!(
            "CAVEAT          only {} bits of headroom below R (less than one 31-bit \
             lane).\n                Every verdict above assumes the value is below \
             R; add primes\n                before trusting one at this margin.",
            rb.saturating_sub(vb)
        );
    }
}

fn check_expected(expect: &Option<String>, value: &Big) -> i32 {
    match expect {
        None => 0,
        Some(dec) => {
            let want = Big::from_dec_str(dec).expect("--value needs a decimal integer");
            if *value == want {
                println!("expected        matches --value");
                0
            } else {
                println!("expected        DOES NOT MATCH --value ({want})");
                3
            }
        }
    }
}
