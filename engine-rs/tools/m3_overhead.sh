#!/usr/bin/env bash
# What the M3 integrity layer costs, measured rather than estimated.
#
# Four runs of the same N, same prime, same split, same --ram-cap, differing
# only in which checks are on:
#
#   1. neither             the M2 build's behaviour
#   2. read-back only      each phase re-derives the digest of the array it
#                          reads and compares it with what the phase that wrote
#                          it committed to
#   3. read-back + audits  plus the 1/64 spot-check re-execution
#   4. read-back + audits at 1/8, to check the cost scales with the rate
#
# All four must produce the same run hash and the same residue: an instrument
# that changed the measurement would be worthless.
#
# ~10 minutes on the reference box. Long runs must not sit in a foreground
# shell:  setsid nohup tools/m3_overhead.sh > overhead.log 2>&1 &
set -uo pipefail
cd "$(dirname "$0")/.."

DIR=${1:-${TMPDIR:-/tmp}/m3-overhead}
N=${N:-19}
CAP=${CAP:-4G}
SPLIT=${SPLIT:-10}

cargo build --release --bin m2run

run() {
  local label=$1; shift
  echo "##### $label"
  rm -rf "$DIR"
  ./target/release/m2run --dir "$DIR" --ram-cap $CAP --split $SPLIT "$@" $N 2>&1 \
    | grep -vE '^phase ' | grep -E 'wall clock|audits|run hash|OEIS|bytes written'
}

run "1. no read-back, no audits" --no-readback --audit-rate 0
run "2. read-back, no audits"                  --audit-rate 0
run "3. read-back, audits 1/64"                --audit-rate 0.015625
run "4. read-back, audits 1/8"                 --audit-rate 0.125

rm -rf "$DIR"
echo "##### OVERHEAD DONE"
