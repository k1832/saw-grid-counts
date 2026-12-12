#!/usr/bin/env bash
# The A003763(14) campaign: Hamiltonian cycles on a 28x28 vertex grid
# (N = 27 cells), 8 packed passes = 16 CRT lanes, integrity-covered.
# The run_a27.sh twin; the a(27) driver is untouched.
# Run inside tmux on the box:  bash deploy/run_ham28.sh [start_pass] [end_pass]
# Several boxes can split the passes: give each a disjoint range.
# Stops loudly on the first integrity failure. Artifacts (manifests,
# logs, attestations, residues — kilobytes) accumulate in ~/ham28-artifacts;
# arrays are deleted after each pass attests.
#
# SIZING, from `m2run --plan --problem hamcycle --weight packed2 --split 13
# --ram-cap 20G 27` (2026-09-11): arr0 1.66 TB + arr1 2.25 TB = 3.91 TB live on
# /mnt/scratch, 109.55 TB written per pass, largest unit 8.43 GB, hence ~42.3 GB
# resident with the pipeline's third buffer and the audit snapshots (the 2.5x
# --ram-cap rule bounds it at 53.7 GB). That is the 64 GB box. Splits 11 and 12
# do NOT fit --ram-cap 20G: a phase-B unit is one whole prefix bucket, 19.8 GB
# at split 11 and 12.9 GB at split 12, so the sweep would assert on its unit
# buffers. Split 14 gives the same 8.43 GB unit over twice as many, half as
# long, spans — 13 keeps the I/O the a(27) fleet measured.
#
# WHY 16 LANES: rnscheck reconstructs from the k-2 = 14 smallest schedule
# primes (the two largest stay redundant for fault location, CLAUDE.md §5).
# engine_rs::prime_schedule(16) is 2147483647 down to 2147483249, all within
# 400 of 2^31, so R = product of the 14 smallest = 434 bits = 131 digits.
# lit/b003763.txt gives A003763(13) = 101 digits with a(13)/a(12) = 6.52e15,
# and that ratio is itself rising ~22x a step, so A003763(14) lands at
# 117-118 digits = 387-391 bits: ~43 bits of headroom below R, more than the
# 31-bit lane rnscheck wants before it trusts a verdict. V < R is a hypothesis,
# not a measurement, so the run refuses anything but a CONSISTENT verdict with
# no thin-margin CAVEAT.
set -euo pipefail
cd ~/certified-saw-grid/engine-rs
BIN=./target/release
ART=~/ham28-artifacts
mkdir -p "$ART"
START=${1:-0}
END=${2:-7}

for P in $(seq "$START" "$END"); do
  DIR=/mnt/scratch/ham28-p$P
  if [ -f "$ART/pass$P.attestation" ] && grep -q "0 failed" "$ART/pass$P.attestation"; then
    echo "=== pass $P already attested, skipping ==="
    continue
  fi
  echo "=== pass $P -> $DIR ($(date -u)) ==="
  if [ -f "$DIR/checkpoint.txt" ]; then
    RESUME=--resume
  else
    RESUME=""
    mkdir -p "$DIR"
  fi
  # IO_THREADS: 16 for local NVMe (the default), ~64 for a network volume,
  # 4-8 on spinning disks where concurrent spans cost seeks.
  $BIN/m2run --dir "$DIR" --problem hamcycle --weight packed2 --pass "$P" --split ${SPLIT:-13} \
    --ram-cap ${RAM_CAP:-20G} --io-threads ${IO_THREADS:-16} --audit-rate 0.015625 $RESUME 27 2>&1 | tee -a "$ART/pass$P.log"
  $BIN/m3verify --dir "$DIR" 2>&1 | tee "$ART/pass$P.attestation"
  grep -q "0 failed" "$ART/pass$P.attestation" || { echo "ATTESTATION FAILED, pass $P — stopping"; exit 1; }
  cp "$DIR/manifest.txt" "$ART/pass$P.manifest"
  cat "$DIR/residues.txt" >> "$ART/residues-ham28.txt"
  rm -f "$DIR"/arr*.bin
  echo "=== pass $P attested and cleaned ($(date -u)) ==="
done

[ "$END" -lt 7 ] && { echo "Range complete (passes $START..$END). Gather all boxes' residues before CRT."; exit 0; }
# No --value: A003763(14) is not known, which is the point. The verdict is the
# claim, and it is only worth as much as the margin printed beside it.
echo "=== CRT reconstruction (no known value: A003763(14) would be new) ==="
$BIN/rnscheck "$ART/residues-ham28.txt" 2>&1 | tee "$ART/crt-verdict.txt" || true
grep -qE "^verdict +CONSISTENT$" "$ART/crt-verdict.txt" || { echo "CRT VERDICT IS NOT CONSISTENT — see $ART/crt-verdict.txt"; exit 1; }
grep -q "^CAVEAT" "$ART/crt-verdict.txt" && { echo "CRT margin too thin for the V < R hypothesis — add passes before believing this"; exit 1; }
awk '$1 == "value" && NF == 2 {print $2}' "$ART/crt-verdict.txt" > "$ART/A003763-14.txt"
echo "A003763(14) = $(cat "$ART/A003763-14.txt")"
echo "Campaign complete. Fetch ~/ham28-artifacts."
