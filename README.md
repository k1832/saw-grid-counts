# saw-grid-counts

Programs, campaign records and paper source for the preprint *Reproducing
A007764 and Extending Two Hamiltonian Sequences: An Out-of-Core Frontier Sweep
with an Integrity Layer* (Keita Morisaki). The programs count self-avoiding
walks between opposite corners of a square grid (OEIS A007764), and
Hamiltonian paths and cycles on the same grid (A001184, A003763). The paper's
PDF is attached to each release.

Each pass of a count computes it modulo one or two primes. These remainders
are its *residues*. Combining the residues of all passes gives the exact count,
a step called the *reconstruction*. The campaigns used two more primes than the
value needs, so under conditions the paper states, a single wrong residue is
detected and named. The *integrity layer* is these extra primes plus chained
hashes of everything each phase writes, checked again when it is read back,
and reruns of randomly chosen pieces of work.

## What is where

| Path | Contents |
| --- | --- |
| `engine-rs/` | The Rust engine (in memory and on disk) with its integrity layer, the verifier `m3verify`, the reconstruction tool `rnscheck`, the separately written Hamiltonian program `hamref`, and the tests. `engine-rs/README.md` is the development log; it holds the raw performance rows the paper cites. |
| `engine.py`, `mitm.py`, `sumcheck.py` | The Python prototypes and the sum-check demonstration. |
| `tools/` | The separate reconstruction re-check (`crt_recheck.py`), the separately written lemma check of Appendix A (`glue_indep_check.py`), drawing-level checks of the same lemma (`bruteglue*.py`), and the script that derives the dates of the timeline figure. |
| `deploy/` | The scripts that set up and drove every campaign, kept as they ran. |
| `artifacts/` | For every pass: log, manifest, attestation and residues. Also the reconstruction verdicts, memory-error and drive readings, costs, and the logs of the reproduction runs. |
| `lit/` | OEIS b-files, four of which the tests read as ground truth, and snapshots of four OEIS entries taken in October 2026. |
| `paper/` | LaTeX source. `make` builds `main.pdf`, and `make check` fails on bad line breaks or missing references. |
| `COMMIT-MAP.txt` | Old commit ids and their public commits (see below). |

Logs and file names give grid sizes in cells per side, one fewer than
vertices per side. The paper counts vertices.

## Rerunning the checks of the paper (Section 7.5)

**Minutes, on any Linux machine with a Rust compiler.** The test suite checks
a(2) to a(14) exactly against the published values. The small demonstration
runs the whole integrity layer at 15 vertices per side and then injects
deliberate faults to show that each one is caught.

    cd engine-rs
    cargo test --release
    N=14 CAP=4M SPLIT=7 tools/m3_demo.sh

**Hours, on a desktop like ours (64 GB of memory).** The headers of
`m3_demo.sh` and `m2_a25.sh` give their run time and disk needs. Each line
below starts its job detached, so it survives a closed terminal. Run them one
at a time: each needs most of the machine, and the cost measurement is only
valid alone. Write the Hamiltonian runs to a new folder, never to the default
`artifacts/ham`, and keep the memory cap, which stops an overshoot from taking
the desktop down.

    cd engine-rs
    setsid nohup tools/m3_demo.sh > m3demo.log 2>&1 &          # 20 vertices per side
    setsid nohup tools/m3_overhead.sh > overhead.log 2>&1 &    # cost of the integrity layer
    setsid nohup tools/regate.sh --long > regate.log 2>&1 &    # regression test
    setsid nohup tools/m2_a25.sh > a25.log 2>&1 &              # the desktop pass of a(25)
    setsid nohup systemd-run --user --scope -p MemoryMax=45G -p MemorySwapMax=0 \
        bash tools/ham_records.sh /tmp/ham > ham.log 2>&1 &    # in-memory Hamiltonian terms

**Seconds, on the released files.** The campaigns took days to weeks on
rented machines. Checking their records is fast. From the repository root,
after `cargo build --release --bins` in `engine-rs/`:

    # Verify one pass (artifacts/repro/a26-p2-verify-2026-10-18.log records this run)
    DIR=$(mktemp -d)
    cp artifacts/a26/p2/pass2.manifest   $DIR/manifest.txt
    cp artifacts/a26/p2/residues-a26.txt $DIR/residues.txt
    engine-rs/target/release/m3verify --dir $DIR --no-array

    # Reconstruct a(26) from its 20 residues and compare it with the published value
    engine-rs/target/release/rnscheck --value "$(awk '$1 == 26 {print $2}' lit/b007764.txt)" \
        artifacts/a26/residues-all.txt

    # Re-check the reconstruction of A003763(14), the new cycle term, including
    # every reconstruction that leaves out two residues
    python3 -I tools/crt_recheck.py artifacts/ham28/hel2/residues-ham28.txt \
        artifacts/ham28/hel2/A003763-14.txt

The same re-check works for a(27):

    awk '$1 == 27 {print $2}' lit/b007764.txt > /tmp/a27.txt
    python3 -I tools/crt_recheck.py artifacts/a27/hel1/residues-a27.txt /tmp/a27.txt

## Commit ids in the records

Manifests, logs and the paper name the engine build of each run by a commit
id, for example `code=engine-rs-0.1.0+git=247b8bb...`. These ids come from the
project's private working repository. This public history was made from it
by removing files that are not published. That rewrite kept every commit's
files under `engine-rs/` as they were, and it set every commit's date to the
release day, so the history shows what changed and in which order, not when.
The manifests are hash-chained, so they keep the old ids.

`COMMIT-MAP.txt` is written when the public history is made. Each line pairs
an old id with the public commit whose `engine-rs/` tree is identical (the same
git tree id), so `git show <public id>` shows the source that a record names.
A few old commits changed only unpublished files; each of those maps to the
public commit with the same tree. `tools/timeline/dates.py` looks old ids up in
this file. The few bounds it takes from commit times print as empty here, and
the paper's timeline figure keeps the values from the private history.

## Notes on the recorded files

- **"CLAUDE.md" and "the brief".** Old logs, comments and program output
  mention `CLAUDE.md`, for example "per CLAUDE.md §5" in the campaign
  verdicts (`crt-verdict.txt`, `crt.txt`). It was the project's private working brief, and
  `engine-rs/README.md` calls it "the brief". The rules those mentions point
  to are: every run uses at least two more primes than the value needs, two independent
  implementations must agree before a value is trusted, and OEIS b-files are
  the only ground truth. The paper's provisioning rule (Section 5) is the
  public statement of the first. `engine-rs/README.md` and some comments
  still give the brief's early plan of 19 + 2 primes for a(28). Under the
  paper's rule (Section 9), a(28) needed 20 + 2 while it was a new term,
  and 19 + 2 now that it is published.
- **Verdict wording.** When the campaigns ran, `rnscheck` named the brief as
  the source of its "2 redundant" assumption, and its located-fault message
  stated only one of its two hypotheses. It now states both, as the paper does:
  the value is below the product of the primes, and at most one residue is wrong.
  It also says that a located fault means "rerun that pass". Every campaign
  verdict is CONSISTENT. The only recorded located fault is the deliberately
  injected one in `artifacts/repro/m3-demo-2026-10-18.log`.
- **`artifacts/a26/p9/crt-verdict.txt` holds an error message, not a
  verdict.** The machine that ran the last a(26) pass tried a reconstruction
  from its own two residues, which leaves no extra primes. The a(26)
  verdict over all 20 residues is `artifacts/a26/crt-verdict.txt`.
- **Resumed passes.** In the manifest of a pass that was stopped and resumed,
  the `final` line's `units=` and `audited=` count only the last process. The
  phase lines hold the full counts, and the verifier's audit-coverage check
  sums them. For a(27) pass 3 the final line says 67584 units and 1055
  audited, and the phase lines sum to 110592 and 1723.
- **Masked details.** When the public history was made, order numbers, a
  host name, home-directory paths and temporary folder names were masked in a
  few records. None of
  those files is in a hash chain or read by the verifier.
- **URLs.** URLs recorded in old scripts, logs and notes, such as the clone URL in
  `deploy/`, refer to the project's private working repository. So do
  pointers in them to files that were not published.

## Licences

- Code: MIT, see `LICENSE`.
- Data, artifacts and documentation, including the paper source:
  [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
- `lit/b*.txt` and `lit/oeis-2026-10/*.txt` are copies of OEIS b-files and
  entries (A001184, A003763, A007764, A096969, A120443, A121788). They stay
  under [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/), as
  the OEIS publishes them. Source: The On-Line Encyclopedia of Integer
  Sequences, OEIS Foundation Inc., <https://oeis.org>.
- `paper/sn-jnl.cls` and `paper/sn-basic.bst` are Springer Nature's LaTeX
  template, under the LaTeX Project Public License (LPPL).

## Citing

See `CITATION.cff`.
