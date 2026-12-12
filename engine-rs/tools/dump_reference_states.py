"""Regenerate the tests/fixtures/*.txt parity dumps from the Python reference.

Run from anywhere:  python3 engine-rs/tools/dump_reference_states.py

Format: sorted `state<TAB>weight` lines, ACC last. A slot renders as its code
letter (F/T/E/D/X) or, for a partner link, the bare partner slot index. The
Rust side produces the same strings via `engine_rs::dump_states`.
"""
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
OUT_DIR = os.path.join(os.path.dirname(HERE), "tests", "fixtures")

sys.path.insert(0, REPO)
from engine import ACC, sweep  # noqa: E402

CASES = {
    # name: (nrows, ncols, terminals, keep_last_row, last_row_rights)
    "py_states_3x5": (3, 5, {(0, 0)}, True, False),
    "py_states_4x5": (4, 5, {(0, 0), (3, 4)}, True, True),
    "py_states_5x5": (5, 5, {(0, 0), (4, 4)}, True, True),
}


def canonical(state):
    return ",".join(str(code) for code in state)


for name, (nrows, ncols, terminals, keep, rights) in CASES.items():
    _, states, _ = sweep(nrows, ncols, terminals, keep_last_row=keep,
                         last_row_rights=rights)
    lines = sorted(f"{canonical(st)}\t{cnt}" for st, cnt in states.items()
                   if st != ACC)
    if ACC in states:
        lines.append(f"ACC\t{states[ACC]}")
    path = os.path.join(OUT_DIR, name + ".txt")
    with open(path, "w") as f:
        f.write("\n".join(lines) + "\n")
    print(f"{name}: {len(lines)} lines -> {path}")
