#!/usr/bin/env bash
# In-RAM record runs for the Hamiltonian problems (desktop, no scratch files):
# packed2 passes of bench2 --inplace, residues collected per (problem, N) and
# reconstructed with rnscheck (>= 2 redundant lanes everywhere).
#   bash tools/ham_records.sh [outdir]      default artifacts/ham (repo root)
# Jobs: A001184(9,10,11) = hampath N=18,20,22 (new terms), A003763(11,12) =
# hamcycle N=21,23 (reproductions of Karavaev 2010 / Pettersson 2014).
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=${1:-../artifacts/ham}
mkdir -p "$OUT"
cargo build --release --bin bench2 --bin rnscheck 2>&1 | tail -1
BIN=./target/release
COMMIT=$(git rev-parse --short HEAD)$(git diff --quiet || echo +dirty)
B3763=../lit/b003763.txt

# The box has 64 GB and the in-place sweep holds threads x max-group of
# scratch on top of the array: hamcycle N=23 at 8 B reached 57 GB and was
# OOM-killed twice (2026-09-06), taking the terminal session with it. So
# that job runs mp32 (4 B, one lane per run, 12 runs), and the whole script
# should be run under a cgroup memory cap so an overshoot kills bench2 and
# not the desktop session (ulimit -v is useless here: rayon and the rank
# tables reserve far more virtual space than they touch, and a 50 GB -v cap
# aborted an 8 GB run):
#   systemd-run --user --scope -p MemoryMax=45G -p MemorySwapMax=0 bash tools/ham_records.sh
# (hampath N=22 at 8 B reached 51 GB RSS: in-place scratch is threads x the
# largest group, so anything past ~2e9 slots runs mp32 here.)
# problem N weight runs [known value]   (packed2: 2 lanes per run; mp32: 1)
JOBS=(
  "hampath 18 packed2 5"
  "hamcycle 21 packed2 5 $(awk '$1 == 11 {print $2}' $B3763)"
  "hampath 20 packed2 6"
  "hampath 22 mp32 12"
  "hamcycle 23 mp32 12 $(awk '$1 == 12 {print $2}' $B3763)"
)

for job in "${JOBS[@]}"; do
  set -- $job
  P=$1; N=$2; W=$3; PASSES=$4; KNOWN=${5:-}
  D="$OUT/$P-N$N"
  mkdir -p "$D"
  RES="$D/residues.txt"
  [ -f "$RES" ] || echo "# $P N=$N cells ($((N+1))x$((N+1)) vertices), bench2 --inplace $W, code=$COMMIT" > "$RES"
  for I in $(seq 0 $((PASSES-1))); do
    LOG="$D/pass$I.log"
    if [ -f "$LOG" ] && grep -q "^ *$N " "$LOG"; then
      echo "== $P N=$N pass $I already done"; continue
    fi
    echo "== $P N=$N pass $I ($(date -u))"
    $BIN/bench2 --problem "$P" --inplace --weight "$W" --pass "$I" "$N" 2>&1 | tee "$LOG"
    if [ "$W" = packed2 ]; then
      # header: "... pass I: lane 0 = P0, lane 1 = P1"; row: N ... lo hi
      P0=$(grep -o 'lane 0 = [0-9]*' "$LOG" | grep -o '[0-9]*$')
      P1=$(grep -o 'lane 1 = [0-9]*' "$LOG" | grep -o '[0-9]*$')
      read -r LO HI < <(awk -v n="$N" '$1 == n {print $(NF-1), $NF}' "$LOG")
      printf '%s %s %s-N%s-p%s\n%s %s %s-N%s-p%s\n' "$P0" "$LO" "$P" "$N" "$I" "$P1" "$HI" "$P" "$N" "$I" >> "$RES"
    else
      # header: "mp32 schedule entry I = P"; row: N ... residue
      P0=$(grep -o 'entry [0-9]* = [0-9]*' "$LOG" | grep -o '[0-9]*$')
      R=$(awk -v n="$N" '$1 == n {print $NF}' "$LOG")
      printf '%s %s %s-N%s-p%s\n' "$P0" "$R" "$P" "$N" "$I" >> "$RES"
    fi
  done
  if [ -n "$KNOWN" ]; then
    $BIN/rnscheck "$RES" --value "$KNOWN" 2>&1 | tee "$D/crt.txt" || true
  else
    $BIN/rnscheck "$RES" 2>&1 | tee "$D/crt.txt" || true
  fi
done
echo "all jobs done ($(date -u))"
