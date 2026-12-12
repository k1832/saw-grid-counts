#!/usr/bin/env bash
# M2 gate 3: a(25) = N = 24 cells, out of core, beyond RAM.
#
# One `packed2` pass retires both of the milestone's primes — schedule entries
# 0 and 1 are the lane pair of `PrimePair::from_schedule(0)` — in one traversal
# of 313 GB of files. Expect ~7 h and ~7.8 TB written on the reference box, and
# check `df` for at least 400 GB free first.
#
# Never run this in a foreground shell:
#   setsid tools/m2_a25.sh > a25.log 2>&1 &
# It checkpoints after every phase, so a kill (or a reboot) costs one phase:
#   setsid tools/m2_a25.sh --resume > a25-resume.log 2>&1 &
set -uo pipefail
cd "$(dirname "$0")/.."

DIR=${M2_DIR:-${TMPDIR:-/tmp}/m2-a25}
cargo build --release --bin m2run
exec ./target/release/m2run \
  --dir "$DIR" \
  --ram-cap 24G \
  --weight packed2 --pass 0 \
  --split 8 \
  "$@" \
  24
