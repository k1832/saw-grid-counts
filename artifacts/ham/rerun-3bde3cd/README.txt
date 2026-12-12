Spot check of the two in-memory rows built from "f32ea29+dirty" (A001184(11) =
hampath N=22 cells, A003763(12) = hamcycle N=23 cells). On 2026-12-12 a clean
worktree of commit 3bde3cd3f90cb5fdc54b354187a7ba5540b52723 was built with
`cargo build --release --bin bench2` and one pass of each was rerun on the desktop:
  ./target/release/bench2 --problem hampath  --inplace --weight mp32 --pass 0 22
  ./target/release/bench2 --problem hamcycle --inplace --weight mp32 --pass 0 23
Both residues modulo 2147483647 equal the p0 lines of ../hampath-N22/residues.txt
(1687964967) and ../hamcycle-N23/residues.txt (1476658118); the transition and
peak-state counts equal the original pass0.log files.
