#!/usr/bin/env bash
# Re-verification gate after ANY engine change (CLAUDE.md sec 8 invariant).
# Runs the full suite, the medium b-file checks, and the N=20 shakedown hash.
# Usage: tools/regate.sh [--long]   (--long adds the a(21)/a(22) b-file runs)
set -euo pipefail
cd "$(dirname "$0")/.."
WANT_HASH=1334d58438947e1809dce1a06cebda715b901c538ee3a9b1bf4a5b0f88af1e01
echo "== hygiene"; cargo fmt --all --check; cargo clippy --all-targets --release -- -D warnings
echo "== full suite (release)"; cargo test --release 2>&1 | grep -E "^test result|FAILED" | awk '/test result/ {s+=$4; f+=$6} /FAILED/ {print} END {print s" passed, "f" failed"; if (f>0) exit 1}'
echo "== b-file residues a(14)..a(20) (ignored tests)"
cargo test --release -- --ignored modp_a14_through_a16_match_bfile compact_modp_a14_through_a18_match_bfile parallel_modp_a16_through_a20_match_bfile 2>&1 | grep -E "^test result|FAILED"
if [ "${1:-}" = "--long" ]; then
  echo "== b-file residues a(21), a(22) (long)"
  cargo test --release -- --ignored parallel_modp_a21_a22_match_bfile 2>&1 | grep -E "^test result|FAILED"
  echo "== b-file residue A003763(10) = hamcycle N=19 (long)"
  cargo test --release -- --ignored ham_cycles_match_b003763_at_n19_mod_p61 2>&1 | grep -E "^test result|FAILED"
fi
echo "== N=20 out-of-core shakedown hash"
D=$(mktemp -d /tmp/regate.XXXXXX)
./target/release/m2run --dir "$D" --weight packed2 --pass 0 --split 10 --ram-cap 4G --audit-rate 0.015625 20 2>&1 | grep -E "run hash|OEIS" | tee "$D/summary"
grep -q "$WANT_HASH" "$D/summary" && echo "SHAKEDOWN HASH OK" || { echo "SHAKEDOWN HASH MISMATCH"; exit 1; }
./target/release/m3verify --dir "$D" 2>&1 | grep -E "checks,"
rm -rf "$D"
echo "== REGATE PASSED"
