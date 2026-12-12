#!/usr/bin/env python3
"""Data for the state-count figure: the closed form beside the measured peaks.

Writes four space-separated tables, one per plotted series, into the directory
given on the command line (default: the directory holding this script).

  statecounts-closed.dat   n  states   closed form M_{n+1} - M_{n-1}, n = 5..29
  statecounts-compact.dat  n  states   measured peak, two bits per slot
  statecounts-partner.dat  n  states   measured peak, partner index per slot
  statecounts-step.dat     n  ratio    closed form at n over closed form at n-1

n is vertices per side, the published index of A007764; the measured tables
below are indexed by cells per side N = n - 1, as the engine reports them, and
are converted on the way out.  Both measured series are peak live states over
one sweep.  The two encodings differ in what a slot stores, not in the walks
counted, so the partner-index series is the same computation in a larger state
space.

The closed form is asserted against every measured point of the compact series,
which is the check that the figure's central claim (the filled circles lie on
the line) holds for the numbers actually plotted.
"""
import os
import sys

# Peak live states of the compact encoding, by cells per side.
# Source: engine-rs/README.md, the single-thread and parallel benchmark tables
# and the live-state ratio table.  Every row was run on the desktop.
COMPACT_PEAK = {
    4: 42, 6: 272, 8: 1865, 10: 13323,
    12: 98123, 13: 268737, 14: 739833, 15: 2046207, 16: 5682915,
    17: 15842505, 18: 44315637,
    19: 124348275, 20: 349911204, 21: 987212856, 22: 2791964574,
    23: 7913642086,
}

# Peak live states of the encoding that stores a partner index per slot, by
# cells per side.  Source: exact counts measured with engine.py (N = 4..11)
# and engine-rs (N = 12..16, engine-rs/README.md "Peak live mate-states"), and
# engine-rs/README.md (side-by-side comparison) for N = 17.
PARTNER_PEAK = {
    4: 54, 5: 136, 6: 348, 7: 904, 8: 2377, 9: 6316, 10: 16933,
    11: 45750, 12: 124447, 13: 340536, 14: 936771, 15: 2589102,
    16: 7186227, 17: 20022108,
}

N_MIN, N_MAX = 5, 29          # vertices per side


def motzkin(upto):
    """M_0 .. M_upto.  M_k counts paths of k up, down and level steps that
    start and end at height zero and never go below it."""
    m = [1, 1]
    for k in range(2, upto + 1):
        m.append(m[k - 1] + sum(m[i] * m[k - 2 - i] for i in range(k - 1)))
    return m


def write(path, header, rows):
    with open(path, "w") as f:
        f.write(header + "\n")
        for row in rows:
            f.write(" ".join(str(v) for v in row) + "\n")
    print(f"{len(rows):3d} rows -> {path}")


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.dirname(
        os.path.abspath(__file__))
    m = motzkin(N_MAX + 2)
    closed = {n: m[n + 1] - m[n - 1] for n in range(2, N_MAX + 1)}

    for cells, peak in COMPACT_PEAK.items():
        assert closed[cells + 1] == peak, (cells, peak, closed[cells + 1])

    write(os.path.join(out, "statecounts-closed.dat"), "n states",
          [(n, closed[n]) for n in range(N_MIN, N_MAX + 1)])
    write(os.path.join(out, "statecounts-compact.dat"), "n states",
          [(cells + 1, peak) for cells, peak in sorted(COMPACT_PEAK.items())])
    write(os.path.join(out, "statecounts-partner.dat"), "n states",
          [(cells + 1, peak) for cells, peak in sorted(PARTNER_PEAK.items())])
    write(os.path.join(out, "statecounts-step.dat"), "n ratio",
          [(n, round(closed[n] / closed[n - 1], 4))
           for n in range(N_MIN, N_MAX + 1)])


if __name__ == "__main__":
    main()
