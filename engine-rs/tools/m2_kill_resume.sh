#!/usr/bin/env bash
# M2 gate 4, the hard way: SIGKILL an out-of-core run mid-phase and resume it.
#
# `cargo test` cannot SIGKILL itself, so the in-crate version of this gate
# (`resuming_reproduces_the_uninterrupted_run`) stops cleanly with
# `--stop-after` instead. This script does the real thing: an uninterrupted
# reference run, then a run killed while it is writing an array file, then
# `--resume`. The two must agree on the residue *and* on the run hash.
#
# Usage: tools/m2_kill_resume.sh [N] [DIR]
set -euo pipefail
cd "$(dirname "$0")/.."

N=${1:-19}
DIR=${2:-${TMPDIR:-/tmp}/m2-kill-$$}
BIN=./target/release/m2run
CAP=128M
KEYS='^(run hash|OEIS a\(|bytes written|transitions )'

cargo build --release --bin m2run
rm -rf "$DIR-whole" "$DIR-part"

echo "--- uninterrupted reference, N = $N"
$BIN --dir "$DIR-whole" --ram-cap $CAP "$N" 2>&1 | grep -E "$KEYS"

echo "--- same run, SIGKILL mid-phase"
$BIN --dir "$DIR-part" --ram-cap $CAP "$N" > "$DIR-part.log" 2>&1 &
PID=$!
sleep 12
kill -9 $PID
wait $PID 2>/dev/null || true
echo "phases logged before the kill: $(grep -c '^phase ' "$DIR-part.log")"
grep -E 'phases_done|chain' "$DIR-part/checkpoint.txt"

echo "--- resuming"
$BIN --dir "$DIR-part" --ram-cap $CAP --resume "$N" 2>&1 | grep -E "$KEYS"

rm -rf "$DIR-whole" "$DIR-part" "$DIR-part.log"
