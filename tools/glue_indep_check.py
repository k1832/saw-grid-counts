"""Independent check of the joining lemma (odd n) and Prop. A.9 (even n),
written from the definitions of the review packet notes/glue-proof-for-review.md
only. It imports no engine or mitm code, unlike tools/bruteglue.py.

Provenance: written on 2026-10-22 by an external reviewer of that packet (a
separate Claude Code session that was given the packet and the repository),
and adopted unchanged apart from these docstrings. The review is
notes/glue-proof-review-2026-10-22-a.md. "Packet section 3" below means the
packet's definitions, which match Appendix A of the paper.

What it checks, for each n given:
- the sum of u[sigma] y[tau] over legal pairs equals a(n) of A007764;
- Lemma A.6: the bottom counts equal y after the half turn;
- (J3) decided two ways agrees on every pair of states with the same loose
  ends: (i) the graph of joins J is connected, (ii) the alternating sequence,
  run literally;
- for n <= 5, pair by pair: the union is a walk exactly when the pair is legal.
It also checks Lemma A.7 over every pair of pairings, crossing ones included,
for 1, 3, ..., KMAX loose ends (default 9).

Usage: python3 -I tools/glue_indep_check.py 1 2 3 4 5 6 7   (about 35 s)
n = 1 and n = 2 print match=False by design: a corner lies on a cut row there.
Output of the run quoted in the paper: artifacts/glue/indep-check.log.
"""
import sys, itertools
from collections import Counter

A007764 = {1: 1, 2: 2, 3: 12, 4: 184, 5: 8512, 6: 1262816, 7: 575780564}


def grid_edges(n):
    es = []
    for r in range(n):
        for c in range(n):
            if c + 1 < n: es.append(((r, c), (r, c + 1)))
            if r + 1 < n: es.append(((r, c), (r + 1, c)))
    return es


def parts(n):
    """Returns (top, top_less_H, bot, cross, row_top, row_bot)."""
    es = grid_edges(n)
    if n % 2:
        m = (n - 1) // 2
        top = [e for e in es if (e[0][0] == e[1][0] and e[0][0] <= m) or
               (e[0][0] != e[1][0] and e[0][0] < m)]
        H = [e for e in es if e[0][0] == e[1][0] == m]
        bot = [e for e in es if e not in top]
        return top, [e for e in top if e not in H], bot, [], m, m
    m = n // 2 - 1
    top = [e for e in es if e[1][0] <= m]
    cross = [e for e in es if e[0][0] == m and e[1][0] == m + 1]
    bot = [e for e in es if e[0][0] >= m + 1]
    return top, None, bot, cross, m, m + 1


def adj_count(n):
    deg = Counter()
    for a, b in grid_edges(n):
        deg[a] += 1; deg[b] += 1
    return deg


def drawings(D, n, z):
    """All X subset D with D1, D2, D3 (packet section 3), by backtracking."""
    gdeg = adj_count(n)
    Dset = set(D)
    ddeg = Counter()
    for a, b in D:
        ddeg[a] += 1; ddeg[b] += 1
    d3 = {v for v in ddeg if ddeg[v] == gdeg[v]}       # all grid edges in D
    # vertices that become fully decided after edge index i
    seen = Counter(); closes = [[] for _ in D]
    for i, (a, b) in enumerate(D):
        for v in (a, b):
            seen[v] += 1
            if v in d3 and seen[v] == ddeg[v]:
                closes[i].append(v)
    out = []
    deg = Counter(); chosen = []

    def ok_closed(v):
        return deg[v] == 1 if v == z else deg[v] in (0, 2)

    def rec(i):
        if i == len(D):
            if deg[z] == 1 and acyclic(chosen):
                out.append(tuple(chosen))
            return
        a, b = D[i]
        for take in (False, True):
            if take:
                if deg[a] >= 2 or deg[b] >= 2: continue
                deg[a] += 1; deg[b] += 1; chosen.append(D[i])
            if all(ok_closed(v) for v in closes[i]):
                rec(i + 1)
            if take:
                deg[a] -= 1; deg[b] -= 1; chosen.pop()
    rec(0)
    return out


def acyclic(X):
    par = {}
    def f(v):
        while par.get(v, v) != v:
            v = par[v]
        return v
    for a, b in X:
        ra, rb = f(a), f(b)
        if ra == rb: return False
        par[ra] = rb
    return True


def state(X, row, z):
    """(L, mu) with mu a frozenset of frozenset pairs over L + {'corner'}."""
    deg = Counter(); adj = {}
    for a, b in X:
        deg[a] += 1; deg[b] += 1
        adj.setdefault(a, []).append(b); adj.setdefault(b, []).append(a)
    L = frozenset(v[1] for v in deg if v[0] == row and deg[v] == 1)
    ends = [v for v in deg if deg[v] == 1]
    lab = lambda v: 'corner' if v == z else v[1]
    for v in ends:
        assert v == z or v[0] == row, ('degree-1 vertex off the boundary row', v)
    pairs, done = [], set()
    for v in ends:
        if v in done: continue
        prev, cur = None, v
        while True:
            nxt = [w for w in adj[cur] if w != prev]
            if not nxt or (cur != v and deg[cur] == 1): break
            prev, cur = cur, nxt[0]
        done |= {v, cur}
        pairs.append(frozenset((lab(v), lab(cur))))
    return L, frozenset(pairs)


def turn(st, n):
    L, mu = st
    f = lambda x: x if x == 'corner' else n - 1 - x
    return frozenset(f(c) for c in L), frozenset(frozenset(map(f, p)) for p in mu)


def mate(mu):
    d = {}
    for p in mu:
        a, b = tuple(p)
        d[a] = b; d[b] = a
    return d


def legal(sig, bet):
    """J1, J2, and J3 decided by connectivity of the graph of joins."""
    (LA, muA), (LB, muB) = sig, bet
    if LA != LB: return False
    if sum('corner' in p for p in muA) != 1 or sum('corner' in p for p in muB) != 1:
        return False
    par = {}
    def f(v):
        while par.get(v, v) != v: v = par[v]
        return v
    def u(a, b): par[f(a)] = f(b)
    rn = lambda x, c: c if x == 'corner' else x
    for p in muA: a, b = tuple(p); u(rn(a, 'P'), rn(b, 'P'))
    for p in muB: a, b = tuple(p); u(rn(a, 'Q'), rn(b, 'Q'))
    return len({f(v) for v in list(LA) + ['P', 'Q']}) == 1


def alt_sequence(muA, muB, L):
    """Packet section 3 rule, run literally; returns whether it visits all of L."""
    A, B = mate(muA), mate(muB)
    x = A['corner']; seq = [x]; i = 0
    while True:
        if i % 2 == 0:
            if B[x] == 'corner': break
            x = B[x]
        else:
            x = A[x]
            assert x != 'corner', 'sequence reached p'
        assert x not in seq, 'sequence repeated a slot'
        seq.append(x); i += 1
    assert B['corner'] == seq[-1], 'did not end at mu_B(q)'
    return set(seq) == set(L)


def is_walk(G, p, q):
    adj = {}
    for a, b in G:
        adj.setdefault(a, []).append(b); adj.setdefault(b, []).append(a)
    if len(adj.get(p, [])) != 1: return False
    prev, cur, seen, used = None, p, {p}, 0
    while cur != q:
        nxt = [w for w in adj[cur] if w != prev]
        if len(nxt) != 1 or nxt[0] in seen: return False
        prev, cur = cur, nxt[0]; seen.add(cur); used += 1
    return len(adj[q]) == 1 and used == len(G)


def run(n, pairwise):
    p, q = (0, 0), (n - 1, n - 1)
    top, top_less_H, bot, cross, rt, rb = parts(n)
    At = drawings(top, n, p)
    Bt = drawings(bot, n, q)
    u = Counter(state(A, rt, p) for A in At)
    bh = Counter(state(B, rb, q) for B in Bt)
    if n % 2:
        y = Counter(state(Y, rt, p) for Y in drawings(top_less_H, n, p))
    else:
        y = u
    lemmaA6 = all(bh[b] == y[turn(b, n)] for b in bh) and sum(bh.values()) == sum(y.values())
    total = 0; seq_mismatch = 0
    for sig, cs in u.items():
        for tau, ct in y.items():
            tb = turn(tau, n)
            if n >= 3 and sig[0] == tb[0]:
                j3_seq = alt_sequence(sig[1], tb[1], sig[0])
                if j3_seq != legal(sig, tb): seq_mismatch += 1
            if legal(sig, tb):
                total += cs * ct
    line = (f'n={n}: top={len(At)} bot={len(Bt)} states(top)={len(u)} sum={total} '
            f'a(n)={A007764.get(n)} match={total == A007764.get(n)} '
            f'A.6-turn-ok={lemmaA6} seq-vs-graph mismatches={seq_mismatch}')
    if pairwise:
        bad = walks = legal_pairs = 0
        Bs = [(B, state(B, rb, q)) for B in Bt]
        for A in At:
            sa = state(A, rt, p)
            for B, sb in Bs:
                G = list(A) + list(B)
                if n % 2 == 0:
                    if sa[0] != sb[0]: continue      # forced crossing: no union defined
                    G += [((rt, c), (rb, c)) for c in sa[0]]
                w = is_walk(G, p, q); lg = legal(sa, sb)
                walks += w; legal_pairs += lg; bad += (w != lg)
        line += f' | pairwise: walks={walks} legal={legal_pairs} disagreements={bad}'
    print(line, flush=True)


def matchings(items):
    if not items: yield []; return
    a = items[0]
    for i in range(1, len(items)):
        rest = items[1:i] + items[i + 1:]
        for mm in matchings(rest):
            yield [frozenset((a, items[i]))] + mm


def lemmaA7_exhaustive(kmax):
    """All pairings, crossing ones included, for |L| = 1, 3, ..., kmax."""
    for k in range(1, kmax + 1, 2):
        L = list(range(k)); cnt = bad = 0
        MA = [frozenset(mm) for mm in matchings(['corner'] + L)]
        for muA in MA:
            for muB in MA:
                cnt += 1
                bad += alt_sequence(muA, muB, L) != legal((frozenset(L), muA), (frozenset(L), muB))
        print(f'Lemma A.7, |L|={k}: {cnt} pairs of arbitrary pairings, mismatches={bad}')


if __name__ == '__main__':
    lemmaA7_exhaustive(int(__import__("os").environ.get("KMAX", "9")))
    for a in sys.argv[1:]:
        n = int(a)
        run(n, pairwise=n <= 5)
