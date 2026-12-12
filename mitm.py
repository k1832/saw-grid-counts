"""Meet-in-the-middle self-pairing for A007764.

N ODD (even vertex-row count n = N+1): split into two congruent n/2-row
halves. Sweep the TOP half once (terminal s only), dumping the state vector
u on the bottom boundary row. By 180-degree rotational symmetry the
bottom-half sweep vector equals u after slot reversal. The crossing vertical
edges are FORCED: they must be taken exactly at the open-fragment endpoint
columns, so the glue matrix B is a 0/1 pairing: endpoint sets must coincide
and the linked fragments must form a single S-...-T chain (no leftover
cycles).

    a(N) = sum over sigma, tau of u[sigma] * u[tau] * B[sigma, rev(tau)]

N EVEN (odd vertex-row count, shared middle row m = (n-1)/2): partition the
EDGES instead of the rows. The top part takes rows 0..m with row-m
horizontals included; the bottom part takes the verticals below row m and
rows m+1..n-1. Under 180-degree rotation the bottom part maps exactly to
the top part MINUS the row-m horizontals, so a single top sweep yields both
vectors: u (after row-m horizontals) and w (the same sweep stopped before
them, via last_row_rights=False). Every edge of a crossing path lies in
exactly one part, all interface defects sit on row-m vertices (bottom-side
degree there is at most 1: only the single vertical below), and the
combined degree/connectivity conditions reduce to the SAME glue: endpoint
sets coincide, fragments chain into one S..T path, no leftover cycles.

    a(N) = sum over sigma, tau of u[sigma] * w[tau] * B[sigma, rev(tau)]
"""
from collections import defaultdict
from engine import sweep, F, T, E, D


def half_vector(N):
    n = N + 1
    assert n % 2 == 0, "use odd N so halves are congruent"
    h = n // 2
    _, states, _ = sweep(h, n, {(0, 0)}, keep_last_row=True)
    states.pop('ACC', None)
    return states


def reflect(tau, n):
    """Map bottom-half state (its own coords) to top coords: 180-deg rotation."""
    out = []
    for c in range(n):
        v = tau[n - 1 - c]
        out.append(n - 1 - v if isinstance(v, int) else v)
    return tuple(out)


def endpoints(sig):
    return frozenset(c for c, v in enumerate(sig) if v == E or isinstance(v, int))


def glue_ok(sig, tst):
    """sig: top state; tst: bottom state already reflected into top coords."""
    ea, eb = endpoints(sig), endpoints(tst)
    if ea != eb or not ea:
        return False
    sE = [c for c in ea if sig[c] == E]
    tE = [c for c in eb if tst[c] == E]
    if len(sE) != 1 or len(tE) != 1:
        return False
    consumed = set()
    cur = sE[0]                      # S --top-fragment-- cur
    while True:
        if cur in consumed:
            return False
        consumed.add(cur)
        b = tst[cur]                 # continue through the bottom half
        if b == E:                   # reached T
            break
        nxt = b
        if nxt in consumed:
            return False
        consumed.add(nxt)
        t = sig[nxt]                 # continue through the top half
        if t == E:                   # would revisit S
            return False
        cur = t
    return consumed == ea            # no leftover fragments (would be cycles)


def half_vectors_even(N):
    """N even: one sweep shape, run to two depths. u includes the middle
    row's horizontal edges, w stops just before them (the rotated image of
    the bottom edge-part). Prototype runs the sweep twice for clarity; a
    production engine snapshots w mid-sweep and continues to u."""
    n = N + 1
    assert n % 2 == 1, "use even N so the middle vertex row is shared"
    m = (n - 1) // 2
    _, u, _ = sweep(m + 1, n, {(0, 0)}, keep_last_row=True)
    _, w, _ = sweep(m + 1, n, {(0, 0)}, keep_last_row=True,
                    last_row_rights=False)
    u.pop('ACC', None)
    w.pop('ACC', None)
    return u, w


def mitm_count_even(N):
    n = N + 1
    u, w = half_vectors_even(N)
    buckets = defaultdict(list)
    for sig, w1 in u.items():
        buckets[endpoints(sig)].append((sig, w1))
    total = 0
    pairs_checked = 0
    for tau, w2 in w.items():
        tst = reflect(tau, n)
        for sig, w1 in buckets.get(endpoints(tst), ()):
            pairs_checked += 1
            if glue_ok(sig, tst):
                total += w1 * w2
    return total, len(u) + len(w), pairs_checked


def mitm_count(N):
    n = N + 1
    u = half_vector(N)
    buckets = defaultdict(list)
    for sig, w in u.items():
        buckets[endpoints(sig)].append((sig, w))
    total = 0
    pairs_checked = 0
    for tau, w2 in u.items():        # bottom vector == top vector (symmetry)
        tst = reflect(tau, n)
        for sig, w1 in buckets.get(endpoints(tst), ()):
            pairs_checked += 1
            if glue_ok(sig, tst):
                total += w1 * w2
    return total, len(u), pairs_checked


if __name__ == '__main__':
    import time
    oeis = {2: 12, 3: 184, 4: 8512, 5: 1262816, 6: 575780564,
            7: 789360053252, 8: 3266598486981642,
            9: 41044208702632496804}
    for N in range(2, 10):
        t = time.time()
        fn = mitm_count if N % 2 else mitm_count_even
        got, nstates, pairs = fn(N)
        dt = time.time() - t
        ok = 'OK' if got == oeis[N] else 'FAIL'
        print(f'N={N}: mitm={got} {ok}  half-states={nstates} '
              f'bucket-pairs={pairs}  {dt:.2f}s')
