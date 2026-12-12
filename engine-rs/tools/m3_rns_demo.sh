#!/usr/bin/env bash
# rnscheck on the residues this project has actually produced.
#
# Two terms, four measured residues:
#
#   a(24)  N = 23 cells, in-RAM in-place sweep, two `mp32` passes
#            2147483647 -> 841092703
#            2147483629 -> 1116629549
#   a(25)  N = 24 cells, out of core, one `packed2` pass
#            2147483647 -> 1723192222
#            2147483629 -> 2106190305
#
# Two residues are not a redundant set — the provisioning rule wants enough
# primes for the value plus two spares, which the script derives from the
# value's size (14 + 2 for a(24)'s 128 digits, 16 + 2 for a(25)'s 140). The
# rest of each set is a reduction of the published value in
# `lit/b007764.txt`, so what this demonstrates is the *tool*, plus the fact
# that the engine's own residues sit inside the consistent set the published
# value generates. It is not an independent computation of the other lanes,
# and the script says so on every run.
#
# The lane count below is the minimum the rule allows, so `rnscheck` prints its
# thin-margin CAVEAT on these sets (a(24) clears R by 9 bits). That is the tool
# working, not a fault: every verdict is conditional on the value being below R,
# and at nine bits of headroom a value one prime larger would fall outside the
# condition and be reported as a fault. A production run adds a lane.
#
# Seconds. No engine work.
set -uo pipefail
cd "$(dirname "$0")/.."

cargo build --release --bin rnscheck || exit 1
RC=./target/release/rnscheck
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

demo() { # $1 = OEIS index, $2.. = "prime residue" pairs measured here
  local k=$1; shift
  local want; want=$(awk -v k="$k" '$1==k{print $2}' ../lit/b007764.txt)
  # Lanes needed: one 31-bit prime per 31 bits of the value, rounded up, plus
  # the two spares of the provisioning rule. A set sized to the value
  # *exactly* is not enough — the guarantee is that the k-2 SMALLEST primes
  # still cover it.
  local count
  count=$(awk -v d=${#want} 'BEGIN{ printf "%d", int(d * 3.3220 / 31) + 1 + 2 }')
  echo
  echo "==============================================================="
  echo "== OEIS a($k): ${#want} digits, $count primes ($((count - 2)) carry it, 2 redundant)"
  echo "==============================================================="

  $RC --emit "$want" --count "$count" --label "derived-from-b-file" > "$WORK/a$k.txt"

  echo "-- the residues this project measured, against the b-file's:"
  for pair in "$@"; do
    set -- $pair
    local p=$1 v=$2 got
    got=$(awk -v p="$p" '$1==p{print $2}' "$WORK/a$k.txt")
    if [ "$got" = "$v" ]; then echo "   prime $p: measured $v == b-file $got"
    else echo "   prime $p: measured $v != b-file $got   <-- DISAGREEMENT"; fi
    # Substitute the measured value and mark its provenance.
    awk -v p="$p" -v v="$v" '$1==p{printf "%s %s engine-measured\n", p, v; next} {print}' \
      "$WORK/a$k.txt" > "$WORK/tmp" && mv "$WORK/tmp" "$WORK/a$k.txt"
  done

  echo
  echo "-- rnscheck on the full set:"
  $RC "$WORK/a$k.txt" --value "$want"
  echo "   exit $?"

  echo
  echo "-- one residue corrupted (line 4, +1):"
  awk 'NR==4{printf "%s %s corrupted\n", $1, ($2 + 1) % $1; next} {print}' \
    "$WORK/a$k.txt" > "$WORK/bad.txt"
  $RC "$WORK/bad.txt" --value "$want"
  echo "   exit $?"

  echo
  echo "-- two residues corrupted (lines 4 and 9):"
  awk 'NR==4{printf "%s %s corrupted\n", $1, ($2 + 1) % $1; next}
       NR==9{printf "%s %s corrupted\n", $1, ($2 + 7919) % $1; next} {print}' \
    "$WORK/a$k.txt" > "$WORK/bad2.txt"
  $RC "$WORK/bad2.txt" --value "$want"
  echo "   exit $?"
}

# The lane count is derived from the value: a(24) is 128 digits, a(25) is 140.
demo 24 "2147483647 841092703" "2147483629 1116629549"
demo 25 "2147483647 1723192222" "2147483629 2106190305"

echo
echo "NOTE: only the four residues marked 'engine-measured' were computed by"
echo "      this project. The rest are reductions of the published b-file value,"
echo "      so this exercises rnscheck and confirms the engine agrees with the"
echo "      literature on its two lanes — it is not 16 or 18 independent passes."
echo "##### RNS DEMO DONE"
