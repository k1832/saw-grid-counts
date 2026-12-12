#!/usr/bin/env bash
# M2 gate 2: reproduce OEIS a(20) .. a(23) — N = 19 .. 22 cells — out of core,
# with a --ram-cap small enough that every run is hundreds of units and peak RSS
# is a fraction of the array.
#
# Residues go against lit/b007764.txt, which is vertex-indexed: the engine's
# `N` cells is that file's `b[N + 1]`.
#
# ~55 minutes on the reference box. Long runs must not sit in a foreground
# shell that something else may kill:
#   setsid tools/m2_gate2.sh > gate2.log 2>&1 &
set -uo pipefail
cd "$(dirname "$0")/.."

DIR=${1:-${TMPDIR:-/tmp}/m2-gate2}
CAP=256M

cargo build --release --bin m2run

run() {
  echo "##### m2run --ram-cap $CAP $*"
  rm -rf "$DIR"
  ./target/release/m2run --dir "$DIR" --ram-cap $CAP "$@" 2>&1 | grep -vE '^phase '
}

run 19
run 20
run 21
run --split 8 21   # same answer, different file layout
run --split 14 21  # must be refused: the smallest unit does not fit --ram-cap
run 22

rm -rf "$DIR"
echo "##### GATE2 DONE"
