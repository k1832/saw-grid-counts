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

# problem N passes [known value]
JOBS=(
  "hampath 18 5"
  "hamcycle 21 5 $(awk '$1 == 11 {print $2}' $B3763)"
  "hampath 20 6"
  "hamcycle 23 6 $(awk '$1 == 12 {print $2}' $B3763)"
  "hampath 22 7"
)

for job in "${JOBS[@]}"; do
  set -- $job
  P=$1; N=$2; PASSES=$3; KNOWN=${4:-}
  D="$OUT/$P-N$N"
  mkdir -p "$D"
  RES="$D/residues.txt"
  [ -f "$RES" ] || echo "# $P N=$N cells ($((N+1))x$((N+1)) vertices), bench2 --inplace packed2, code=$COMMIT" > "$RES"
  for I in $(seq 0 $((PASSES-1))); do
    LOG="$D/pass$I.log"
    if [ -f "$LOG" ] && grep -q "^ *$N " "$LOG"; then
      echo "== $P N=$N pass $I already done"; continue
    fi
    echo "== $P N=$N pass $I ($(date -u))"
    $BIN/bench2 --problem "$P" --inplace --weight packed2 --pass "$I" "$N" 2>&1 | tee "$LOG"
    # header: "... pass I: lane 0 = P0, lane 1 = P1"; row: N ... lo hi
    P0=$(grep -o 'lane 0 = [0-9]*' "$LOG" | grep -o '[0-9]*$')
    P1=$(grep -o 'lane 1 = [0-9]*' "$LOG" | grep -o '[0-9]*$')
    read -r LO HI < <(awk -v n="$N" '$1 == n {print $(NF-1), $NF}' "$LOG")
    printf '%s %s %s-N%s-p%s\n%s %s %s-N%s-p%s\n' "$P0" "$LO" "$P" "$N" "$I" "$P1" "$HI" "$P" "$N" "$I" >> "$RES"
  done
  if [ -n "$KNOWN" ]; then
    $BIN/rnscheck "$RES" --value "$KNOWN" 2>&1 | tee "$D/crt.txt" || true
  else
    $BIN/rnscheck "$RES" 2>&1 | tee "$D/crt.txt" || true
  fi
done
echo "all jobs done ($(date -u))"
