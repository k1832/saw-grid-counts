"""Reachable frontier-state counts for Hamiltonian variants on the w x w grid graph.

Broken-profile (plug) DP over vertices in row-major order; snapshots are taken at
row boundaries so the reported widths match the A007764 engine's frontier.

State: tuple of w+1 slots (w at a row boundary).  Slot values:
  EMPTY (-1)  no edge in this plug
  TERM  (-2)  open end whose component already carries a degree-1 endpoint
  j >= 0      open end paired with slot j  (non-crossing by construction)

Variants:
  cycle  -- every vertex degree 2                       (A003763)
  corner -- degree 1 at (0,0) and (w-1,w-1), else 2     (A001184)
  free   -- exactly two degree-1 vertices, anywhere     (A096969 / 2)
"""
import sys
from collections import defaultdict
from math import comb

EMPTY, TERM = -1, -2


def apply_vertex(P, c, outD, outR):
    """Process the vertex whose left plug is P[c] and up plug is P[c+1].

    Returns (newstate, kind) with kind 0 = ordinary, 1 = cycle closed,
    2 = path completed; or None if the move is illegal.
    """
    L, U = P[c], P[c + 1]
    Q = list(P)
    Q[c] = EMPTY
    Q[c + 1] = EMPTY
    nin = (L != EMPTY) + (U != EMPTY)
    nout = outD + outR

    if nin == 0:
        if nout == 2:
            Q[c] = c + 1
            Q[c + 1] = c
        elif nout == 1:
            Q[c if outD else c + 1] = TERM
        else:
            return None          # degree 0 -- vertex unvisited
        return tuple(Q), 0

    if nin == 1:
        e = L if L != EMPTY else U
        if nout == 1:
            dst = c if outD else c + 1
            Q[dst] = e
            if e >= 0:
                Q[e] = dst
            return tuple(Q), 0
        if nout == 0:
            if e == TERM:
                return tuple(Q), 2   # both ends of this component now terminal
            Q[e] = TERM
            return tuple(Q), 0
        return None                  # degree 3

    if nout != 0:
        return None                  # degree 3 or 4
    if L == TERM and U == TERM:
        return tuple(Q), 2
    if L >= 0 and L == c + 1:
        return tuple(Q), 1           # the two ends were partners -> cycle
    if L == TERM:
        Q[U] = TERM
    elif U == TERM:
        Q[L] = TERM
    else:
        Q[L] = U
        Q[U] = L
    return tuple(Q), 0


def successors(P, r, c, w, variant):
    L, U = P[c], P[c + 1]
    nin = (L != EMPTY) + (U != EMPTY)
    if variant == 'cycle':
        degs = (2,)
    elif variant == 'corner':
        degs = (1,) if (r, c) in ((0, 0), (w - 1, w - 1)) else (2,)
    else:
        degs = (1, 2)
    out = []
    for d in degs:
        nout = d - nin
        if not 0 <= nout <= 2:
            continue
        for outD in (0, 1):
            outR = nout - outD
            if outR not in (0, 1):
                continue
            if outD and r == w - 1:
                continue
            if outR and c == w - 1:
                continue
            res = apply_vertex(P, c, outD, outR)
            if res is None:
                continue
            Q, kind = res
            if kind == 1 and variant != 'cycle':
                continue                      # a cycle can never be part of a path
            if kind == 2 and variant == 'cycle':
                continue
            if variant != 'cycle' and sum(1 for x in Q if x == TERM) > 2:
                continue
            out.append((Q, kind))
    return out


def process_row(states, r, w, variant, step_sizes=None):
    """states: {frontier(len w): count} above row r -> ({frontier: count}, accepted)."""
    cur = defaultdict(int)
    for f, cnt in states.items():
        P = (EMPTY,) + tuple((x + 1 if x >= 0 else x) for x in f)
        cur[P] += cnt
    acc = 0
    last = (r == w - 1)
    for c in range(w):
        nxt = defaultdict(int)
        final_vertex = last and c == w - 1
        for P, cnt in cur.items():
            for Q, kind in successors(P, r, c, w, variant):
                if kind:
                    if final_vertex and all(x == EMPTY for x in Q):
                        acc += cnt
                    continue
                nxt[Q] += cnt
        cur = nxt
        if step_sizes is not None:
            step_sizes.append(len(cur))
    out = defaultdict(int)
    for P, cnt in cur.items():
        out[P[:w]] += cnt
    return dict(out), acc


def run(w, variant, want_useful=True):
    states = {tuple([EMPTY] * w): 1}
    boundaries = []          # boundaries[r] = forward-reachable set between rows r and r+1
    total = 0
    step_sizes = []          # reachable count after every single-vertex step
    for r in range(w):
        states, acc = process_row(states, r, w, variant, step_sizes)
        total += acc
        if r < w - 1:
            boundaries.append(dict(states))
    # backward pass: completions[r][s] = #ways to finish rows r+1..w-1 from state s
    useful = None
    if want_useful:
        useful = [0] * len(boundaries)
        nxt_comp = None
        for r in range(len(boundaries) - 1, -1, -1):
            comp = {}
            for s in boundaries[r]:
                res, acc = process_row({s: 1}, r + 1, w, variant)
                if r + 1 == w - 1:
                    v = acc
                else:
                    v = sum(m * nxt_comp.get(t, 0) for t, m in res.items())
                if v:
                    comp[s] = v
            useful[r] = len(comp)
            nxt_comp = comp
    return total, [len(b) for b in boundaries], useful, max(step_sizes)


def motzkin(n):
    m = [1, 1]
    while len(m) <= n:
        k = len(m) - 1
        m.append(((2 * k + 3) * m[k] + 3 * k * m[k - 1]) // (k + 3))
    return m[n]


def combinatorial_bound(w, variant):
    if variant == 'cycle':
        return motzkin(w)
    return sum(comb(w, t) * motzkin(w - t) for t in range(3))


OEIS = {
    # A003763: Hamiltonian cycles on the 2n x 2n grid graph (w = 2n)
    'cycle':  {2: 1, 4: 6, 6: 1072, 8: 4638576, 10: 467260456608,
               12: 1076226888605605706, 14: 56126499620491437281263608},
    # A001184: Hamiltonian paths corner to corner on w x w, w odd
    'corner': {1: 1, 3: 2, 5: 104, 7: 111712, 9: 2688307514,
               11: 1445778936756068, 13: 17337631013706758184626},
    # A096969 counts DIRECTED Hamiltonian paths; our DP counts undirected -> 2*ours
    'free':   {n: v // 2 for n, v in {
                   2: 8, 3: 40, 4: 552, 5: 8648, 6: 458696, 7: 27070560,
                   8: 6046626568, 9: 1490832682992, 10: 1460089659025264,
                   11: 1573342970540617696, 12: 6905329711608694708440,
                   13: 33304011435341069362631160}.items()},
}

def peak_bound(w, variant):
    """Full combinatorial size of the widest broken-profile layer (w+1 plugs)."""
    if variant == 'cycle':
        return motzkin(w + 1)
    return sum(comb(w + 1, t) * motzkin(w + 1 - t) for t in range(3))


if __name__ == '__main__':
    variants = sys.argv[1].split(',') if len(sys.argv) > 1 else ['cycle', 'corner', 'free']
    wmax = int(sys.argv[2]) if len(sys.argv) > 2 else 10
    useful_max = int(sys.argv[3]) if len(sys.argv) > 3 else 0
    for variant in variants:
        print(f'=== {variant} ===', flush=True)
        hdr = (f'{"w":>3} {"answer":>26} {"oeis":>8} {"peakStep":>11} {"peakBnd":>12} '
               f'{"occ%":>6} {"rowMax":>10} {"rowBnd":>11} {"useful":>9}')
        print(hdr, flush=True)
        prev = None
        for w in range(2, wmax + 1):
            total, fwd, useful, peak = run(w, variant, want_useful=(w <= useful_max))
            ref = OEIS[variant].get(w)
            tag = '-' if ref is None else ('OK' if ref == total else 'MISMATCH')
            pb = peak_bound(w, variant)
            rb = combinatorial_bound(w, variant)
            mf = max(fwd) if fwd else 0
            mu = max(useful) if useful else 0
            ratio = f'  x{peak/prev:.3f}' if prev else ''
            prev = peak
            print(f'{w:>3} {total:>26} {tag:>8} {peak:>11} {pb:>12} '
                  f'{100.0*peak/pb:>5.1f}% {mf:>10} {rb:>11} {mu:>9}{ratio}', flush=True)
