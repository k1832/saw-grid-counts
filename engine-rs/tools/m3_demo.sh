#!/usr/bin/env bash
# Milestone M3 end-to-end demo: OEIS a(20) with the integrity layer on, then
# every check made to fire.
#
# a(20) is 88 digits, so the provisioning rule's "enough primes plus two
# redundant" is 10 + 2 = 12 lanes, i.e. six `packed2` passes of N = 19 cells.
# Every pass runs with read-back digests and 1/64 spot-check re-execution on,
# leaves a `mac`-chained manifest, and writes its two residues.
#
# Then:
#   PART 2  m3verify reads one run directory and attests to it, timed
#   PART 3  rnscheck reads all twelve residues, reconstructs a(20), and is
#           checked against lit/b007764.txt
#   PART 4  the tamper matrix — seven deliberate corruptions, each of which
#           must produce a loud failure rather than a wrong answer, and one
#           under-instrumented run, which must attest with a visible warning
#
# Nothing here is a certificate: the integrity layer's threat model is random
# hardware faults, and every digest checked is one the prover also computed.
#
# ~25 minutes and ~280 GB written on the reference box. Long runs must not sit
# in a foreground shell:
#   setsid nohup tools/m3_demo.sh > m3demo.log 2>&1 &
#
# The whole thing scales down for a smoke test — `N=14 CAP=4M SPLIT=7
# tools/m3_demo.sh` exercises every case. Measured on the desktop with the
# release build already compiled (artifacts/repro/m3-demo-2026-10-18.log):
# 9.33 s wall clock, six passes of 153,927,360 B written (~0.92 GB), about
# 25 MB peak resident, 25 MB left on disk at the end.
set -uo pipefail
cd "$(dirname "$0")/.."

ROOT=${1:-${TMPDIR:-/tmp}/m3-demo}
N=${N:-19}                 # cells; OEIS index is N + 1
# Small enough that a run is hundreds of units, which is what makes a 1/64
# audit rate sample anything: the rate is a fraction of compute, but the unit
# is its resolution, and a cap that holds the whole array is one unit a phase.
CAP=${CAP:-256M}
SPLIT=${SPLIT:-10}
PASSES=${PASSES:-6}        # packed2 passes: 2 lanes each
OEIS=$((N + 1))

cargo build --release --bins || exit 1
M2=./target/release/m2run
V=./target/release/m3verify
RC=./target/release/rnscheck

rm -rf "$ROOT"; mkdir -p "$ROOT"
RES="$ROOT/residues-a$OEIS.txt"
WANT=$(awk -v k=$OEIS '$1==k{print $2}' ../lit/b007764.txt)

banner() { echo; echo "==============================================================="; echo "== $*"; echo "==============================================================="; }

# ---------------------------------------------------------------------------
banner "PART 1 — $PASSES packed2 passes of N = $N cells (OEIS a($OEIS)), audits on"
# ---------------------------------------------------------------------------
: > "$RES"
for p in $(seq 0 $((PASSES - 1))); do
  DIR="$ROOT/pass$p"
  # Only the first pass keeps its arrays: m3verify re-hashes arr0.bin, and one
  # copy is enough to demonstrate that.
  KEEP=""; [ "$p" = 0 ] && KEEP="--keep"
  echo "----- pass $p"
  $M2 --dir "$DIR" --ram-cap $CAP --split $SPLIT --weight packed2 --pass $p \
      --audit-rate 0.015625 $KEEP $N 2>&1 | grep -vE '^phase ' \
    | grep -E 'weight packed2|wall clock|bytes written|peak RSS|audits|run hash|manifest mac|OEIS'
  grep -v '^#' "$DIR/residues.txt" >> "$RES"
done
echo "----- collected residues"
cat "$RES"

# ---------------------------------------------------------------------------
banner "PART 2 — m3verify: attestation for pass 0 (arrays retained)"
# ---------------------------------------------------------------------------
/usr/bin/time -f "m3verify wall clock: %e s, peak RSS %M KiB" \
  $V --dir "$ROOT/pass0" --residues "$RES"
echo "m3verify exit: $?"

# ---------------------------------------------------------------------------
banner "PART 3 — rnscheck: 12 engine residues -> a($OEIS), against the b-file"
# ---------------------------------------------------------------------------
$RC "$RES" --value "$WANT"
echo "rnscheck exit: $?"

# ---------------------------------------------------------------------------
banner "PART 4 — the tamper matrix: every check made to fire"
# ---------------------------------------------------------------------------
fired() { # $1 = case label, $2 = exit status, $3 = what should have happened
  if [ "$2" = 0 ]; then echo "!! $1: ACCEPTED THE CORRUPTION — gate FAILED"
  else echo "OK $1: failed loudly (exit $2) — $3"; fi
}

# The opposite gate: a run with an instrument switched off is not corrupt, so
# it still attests — but it must say so where a reader cannot miss it, and the
# exit status must stay 0 or the policy has quietly changed.
disclosed() { # $1 = case label, $2 = exit status, $3 = warning count
  if [ "$2" != 0 ]; then echo "!! $1: exit $2 — the pass/fail policy moved"
  elif [ "$3" = 0 ]; then echo "!! $1: attested with no warning — gate FAILED"
  else echo "OK $1: exit 0 with $3 warning(s), and the verdict says so"; fi
}

# Flips bit 0 of the byte at $2 in file $1, with no tool the run itself uses.
flip_bit() {
  local f=$1 at=$2 b nb
  b=$(dd if="$f" bs=1 skip="$at" count=1 2>/dev/null | od -An -tu1 | tr -d ' ')
  nb=$((b ^ 1))
  printf "$(printf '\\%03o' "$nb")" \
    | dd of="$f" bs=1 seek="$at" count=1 conv=notrunc 2>/dev/null
  echo "flipped bit 0 of byte $at in $f ($b -> $nb)"
}

echo
echo "--- (a) one bit flipped in a checkpointed array between phases -> resume refuses"
TA="$ROOT/tamper-a"
$M2 --dir "$TA" --ram-cap $CAP --split $SPLIT --stop-after 4 --keep $N > /dev/null 2>&1
flip_bit "$TA/arr0.bin" $((1 << 20))
$M2 --dir "$TA" --ram-cap $CAP --split $SPLIT --resume --keep $N 2>&1 \
  | grep -E 'does not match its recorded hash' | head -2
fired "(a) resume onto a flipped array" "${PIPESTATUS[0]}" "the checkpoint's array digest did not match the file"

echo
echo "--- (b) one bit flipped in a WRITTEN array mid-run -> the next phase's read-back digest aborts"
$M2 --dir "$ROOT/tamper-b" --ram-cap $CAP --split $SPLIT --inject written-bit:3 $N 2>&1 \
  | grep -E 'FAULT INJECTION ARMED|INTEGRITY FAILURE' | head -2
fired "(b) flipped bit in a written array" "${PIPESTATUS[0]}" "the read-back digest caught it before phase 4 committed"

echo
echo "--- (c) one corrupted residue -> rnscheck locates and corrects it"
awk 'NR==3{printf "%s %s %s\n", $1, ($2 + 12345) % $1, $3; next} {print}' \
  "$RES" > "$ROOT/residues-bad.txt"
diff "$RES" "$ROOT/residues-bad.txt" | head -4
$RC "$ROOT/residues-bad.txt" --value "$WANT"
fired "(c) corrupted residue" "$?" "the faulty lane was named and the value recovered"

echo
echo "--- (d) one edited character in the manifest -> m3verify fails"
cp -r "$ROOT/pass1" "$ROOT/tamper-d"
awk 'NR==6{ n = index($0, " mac="); b = substr($0, 1, n - 1); r = substr($0, n);
            last = substr(b, length(b), 1);
            b = substr(b, 1, length(b) - 1) (last == "0" ? "1" : "0");
            print b r; next } { print }' \
  "$ROOT/pass1/manifest.txt" > "$ROOT/tamper-d/manifest.txt"
echo "edited the last character of manifest line 6 (a phase digest), leaving its mac alone"
$V --dir "$ROOT/tamper-d" --no-array 2>&1 | grep -E 'chain broken|VERDICT'
fired "(d) edited manifest" "${PIPESTATUS[0]}" "the mac chain broke at the edited line"

echo
echo "--- (e) a compute fault in the second execution of an audited unit -> audit aborts"
$M2 --dir "$ROOT/tamper-e" --ram-cap $CAP --split $SPLIT --audit-rate 1.0 \
    --inject audit-replay $N 2>&1 | grep -E 'FAULT INJECTION ARMED|AUDIT FAILURE' | head -3
fired "(e) compute fault during an audit" "${PIPESTATUS[0]}" "the replay disagreed with the first execution"

echo
echo "--- (f) a resume that quietly changed --audit-seed -> the recomputed audit sample disagrees"
# The per-phase `audited=` counts are self-reported. This is what makes them
# checkable: the header records the seed the *first* launch was given, the
# resumed launch draws its sample from a different one, and m3verify redraws
# both from the header and finds the phases after the break claiming a sample
# that seed does not produce. Nothing is edited — the mac chain is intact, the
# run finished, and every other check passes.
TF="$ROOT/tamper-f"
$M2 --dir "$TF" --ram-cap $CAP --split $SPLIT --audit-rate 0.25 --audit-seed 1 \
    --stop-after 8 --keep $N > /dev/null 2>&1
$M2 --dir "$TF" --ram-cap $CAP --split $SPLIT --audit-rate 0.25 --audit-seed 2 \
    --resume --keep $N > /dev/null 2>&1
$V --dir "$TF" 2>&1 | grep -E 'audit sample|checks,|VERDICT'
fired "(f) resumed under a different audit seed" "${PIPESTATUS[0]}" \
      "the audit counts after the break are not the ones the recorded seed draws"

echo
echo "--- (g) one digit changed in residues.txt -> the binding to the manifest breaks"
# residues.txt is written outside the mac chain, so nothing in the manifest
# changes and every hash check stays green. The manifest's own final record
# commits to the same residue, and that is what the file is bound to.
TG="$ROOT/tamper-g"
cp -r "$ROOT/pass2" "$TG"
awk 'NR==2{printf "%s %s %s\n", $1, ($2 + 1) % $1, $3; next} {print}' \
  "$ROOT/pass2/residues.txt" > "$TG/residues.txt"
diff "$ROOT/pass2/residues.txt" "$TG/residues.txt" | head -4
$V --dir "$TG" --no-array 2>&1 | grep -E 'residue binding|checks,|VERDICT'
fired "(g) edited residue file" "${PIPESTATUS[0]}" \
      "the file no longer says what the manifest's final record committed to"

echo
echo "--- (h) a run with --audit-rate 0 -> attests, but not as a covered run"
$M2 --dir "$ROOT/audit-off" --ram-cap $CAP --split $SPLIT --audit-rate 0 $N \
  > /dev/null 2>&1
OUT=$($V --dir "$ROOT/audit-off" --no-array 2>&1); ST=$?
echo "$OUT" | grep -E 'audit coverage|checks,|NOT FULLY COVERED'
disclosed "(h) unaudited run" "$ST" "$(echo "$OUT" | awk '/checks,/{print $5}')"

echo
echo "##### disk used by the demo"
du -sh "$ROOT"
rm -rf "$ROOT"
echo "##### M3 DEMO DONE"
