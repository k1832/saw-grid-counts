#!/usr/bin/env bash
# The a(27) campaign: 10 packed passes of N=26 cells, integrity-covered.
# Run inside tmux on the VM:  bash deploy/run_a27.sh [start_pass] [end_pass]
# Several VMs can split the passes: give each a disjoint range.
# Stops loudly on the first integrity failure. Artifacts (manifests,
# logs, attestations, residues — kilobytes) accumulate in ~/a27-artifacts;
# arrays are deleted after each pass attests.
set -euo pipefail
cd ~/certified-saw-grid/engine-rs
BIN=./target/release
ART=~/a27-artifacts
mkdir -p "$ART"
START=${1:-0}
END=${2:-9}

for P in $(seq "$START" "$END"); do
  DIR=/mnt/scratch/a27-p$P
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
  $BIN/m2run --dir "$DIR" --weight packed2 --pass "$P" --split ${SPLIT:-13} \
    --ram-cap ${RAM_CAP:-20G} --io-threads ${IO_THREADS:-16} --audit-rate 0.015625 $RESUME 26 2>&1 | tee -a "$ART/pass$P.log"
  $BIN/m3verify --dir "$DIR" 2>&1 | tee "$ART/pass$P.attestation"
  grep -q "0 failed" "$ART/pass$P.attestation" || { echo "ATTESTATION FAILED, pass $P — stopping"; exit 1; }
  cp "$DIR/manifest.txt" "$ART/pass$P.manifest"
  cat "$DIR/residues.txt" >> "$ART/residues-a27.txt"
  rm -f "$DIR"/arr*.bin
  echo "=== pass $P attested and cleaned ($(date -u)) ==="
done

[ "$END" -lt 9 ] && { echo "Range complete (passes $START..$END). Gather all VMs' residues before CRT."; exit 0; }
echo "=== CRT reconstruction against the b-file ==="
A26=$(awk '$1 == 27 {print $2}' ../lit/b007764.txt)
$BIN/rnscheck --value "$A26" "$ART/residues-a27.txt" \
  2>&1 | tee "$ART/crt-verdict.txt" || true
echo "Campaign complete. Fetch ~/a27-artifacts."
