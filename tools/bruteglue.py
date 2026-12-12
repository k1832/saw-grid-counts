"""Drawing-level check of the joining lemma.

It enumerates drawings without the sweep, but it imports engine.py (to compare its vectors) and
mitm.py's joining test (to compare verdicts), so it is not independent of those prototypes.

For small n: enumerate drawings of the top / bottom edge sets directly from
the definitions, compute their frontier states (loose-end summaries), compare
the histograms with the engine's vectors, and check that legal pairs are in
bijection with corner-to-corner paths (each legal union is a path, each
illegal union with equal loose-end sets is not, and every path splits into a
legal pair)."""
import os
import sys
from collections import Counter, defaultdict
sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from engine import sweep, E as ENG_E, F, D, T
from mitm import glue_ok, reflect

S_LINK = 'S'   # join to the part's own start corner

def grid_edges(n):
    es = []
    for r in range(n):
        for c in range(n):
            if c + 1 < n: es.append(((r, c), (r, c + 1)))
            if r + 1 < n: es.append(((r, c), (r + 1, c)))
    return es

def is_h(e): return e[0][0] == e[1][0]

def parts(n):
    es = grid_edges(n)
    if n % 2 == 1:
        m = (n - 1) // 2
        top = [e for e in es if (is_h(e) and e[0][0] <= m) or (not is_h(e) and e[0][0] < m)]
        bot = [e for e in es if e not in top]
        return top, [], bot, m, m
    h = n // 2
    top = [e for e in es if max(e[0][0], e[1][0]) <= h - 1]
    bot = [e for e in es if min(e[0][0], e[1][0]) >= h]
    cross = [e for e in es if e not in top and e not in bot]
    return top, cross, bot, h - 1, h

def all_edges_of(v, n):
    r, c = v
    out = []
    for dr, dc in ((0, 1), (0, -1), (1, 0), (-1, 0)):
        rr, cc = r + dr, c + dc
        if 0 <= rr < n and 0 <= cc < n:
            out.append(frozenset((v, (rr, cc))))
    return out

def drawings(edges, n, corner, boundary_row):
    """All X subset of edges: max deg 2, acyclic, corner deg 1, every other
    vertex whose grid edges all lie in `edges` has degree 0 or 2."""
    eset = set(frozenset(e) for e in edges)
    verts = set(v for e in edges for v in e)
    retired = [v for v in verts if all(f in eset for f in all_edges_of(v, n))]
    assert corner in retired
    order = [frozenset(e) for e in edges]
    last = {}
    for i, e in enumerate(order):
        for v in e: last[v] = i
    res = []
    deg = Counter()
    parent = {}
    def find(x):
        while parent.get(x, x) != x: x = parent[x]
        return x
    chosen = []
    def ok_retire(v):
        d = deg[v]
        return d == 1 if v == corner else d in (0, 2)
    def rec(i):
        if i == len(order):
            res.append(frozenset(chosen)); return
        e = order[i]; a, b = tuple(e)
        dying = [v for v in e if last[v] == i and v in retired]
        # skip
        if all(ok_retire(v) for v in dying): rec(i + 1)
        # take
        if deg[a] < 2 and deg[b] < 2 and find(a) != find(b):
            ra, rb = find(a), find(b)
            saved = dict(parent)
            parent[ra] = rb; deg[a] += 1; deg[b] += 1; chosen.append(e)
            if all(ok_retire(v) for v in dying): rec(i + 1)
            chosen.pop(); deg[a] -= 1; deg[b] -= 1
            parent.clear(); parent.update(saved)
    rec(0)
    # vertices never touched by any edge in `edges` but retired: none here
    return res

def state(X, n, row, corner):
    """Loose-end summary on `row`: tuple over columns of None (no loose end),
    S_LINK, or partner column."""
    adj = defaultdict(list)
    for e in X:
        a, b = tuple(e); adj[a].append(b); adj[b].append(a)
    out = []
    for c in range(n):
        v = (row, c)
        if len(adj[v]) != 1: out.append(None); continue
        prev, cur = v, adj[v][0]
        while len(adj[cur]) == 2:
            nxt = adj[cur][0] if adj[cur][0] != prev else adj[cur][1]
            prev, cur = cur, nxt
        if cur == corner: out.append(S_LINK)
        else:
            assert cur[0] == row, (v, cur); out.append(cur[1])
    return tuple(out)

def proj_engine(st):
    return tuple(S_LINK if x == ENG_E else (x if isinstance(x, int) else None) for x in st)

def to_engine(st):
    return tuple(ENG_E if x == S_LINK else (F if x is None else x) for x in st)

def rev(st, n):
    return tuple((n - 1 - x) if isinstance(x, int) else x for x in reversed(st))

def legal(sig, bet):
    """sig: top state; bet: bottom state, both in original coordinates."""
    L = {c for c, x in enumerate(sig) if x is not None}
    if L != {c for c, x in enumerate(bet) if x is not None}: return False
    if [x for x in sig].count(S_LINK) != 1 or [x for x in bet].count(S_LINK) != 1: return False
    cur = sig.index(S_LINK); seen = {cur}
    while True:
        y = bet[cur]
        if y == S_LINK: break
        seen.add(y); cur = sig[y]; seen.add(cur)
    return seen == L

def is_st_path(X, n):
    s, t = (0, 0), (n - 1, n - 1)
    adj = defaultdict(list)
    for e in X:
        a, b = tuple(e); adj[a].append(b); adj[b].append(a)
    if any(len(v) > 2 for v in adj.values()): return False
    if len(adj[s]) != 1 or len(adj[t]) != 1: return False
    if any(len(adj[v]) == 1 for v in adj if v not in (s, t)): return False
    prev, cur, k = None, s, 0
    while cur != t:
        nxt = [x for x in adj[cur] if x != prev]
        prev, cur = cur, nxt[0]; k += 1
    return k == len(X)

def st_paths(n):
    s, t = (0, 0), (n - 1, n - 1)
    out = []
    def rec(v, vis, edges):
        if v == t: out.append(frozenset(edges)); return
        r, c = v
        for dr, dc in ((0, 1), (0, -1), (1, 0), (-1, 0)):
            w = (r + dr, c + dc)
            if 0 <= w[0] < n and 0 <= w[1] < n and w not in vis:
                vis.add(w); edges.append(frozenset((v, w)))
                rec(w, vis, edges)
                edges.pop(); vis.discard(w)
    rec(s, {s}, [])
    return out

def check(n):
    s, t = (0, 0), (n - 1, n - 1)
    top, cross, bot, rtop, rbot = parts(n)
    topd = drawings(top, n, s, rtop)
    botd = drawings(bot, n, t, rbot)
    tops = Counter(state(A, n, rtop, s) for A in topd)
    bots = Counter(state(B, n, rbot, t) for B in botd)
    # engine vectors
    if n % 2 == 1:
        m = rtop
        _, u, _ = sweep(m + 1, n, {s}, keep_last_row=True)
        _, w, _ = sweep(m + 1, n, {s}, keep_last_row=True, last_row_rights=False)
    else:
        _, u, _ = sweep(n // 2, n, {s}, keep_last_row=True); w = u
    u.pop('ACC', None); w.pop('ACC', None)
    up = Counter(); wp = Counter()
    for k, v in u.items(): up[proj_engine(k)] += v
    for k, v in w.items(): wp[proj_engine(k)] += v
    assert up == tops, 'u mismatch'
    bots_rot = Counter({rev(k, n): v for k, v in bots.items()})
    assert wp == bots_rot, 'w / rotated-bottom mismatch'
    # pairs
    byL = defaultdict(list)
    for B in botd:
        b = state(B, n, rbot, t)
        byL[frozenset(c for c, x in enumerate(b) if x is not None)].append((B, b))
    legal_pairs = 0; bad = 0; npairs = 0; code_disagree = 0
    for A in topd:
        a = state(A, n, rtop, s)
        L = frozenset(c for c, x in enumerate(a) if x is not None)
        X = frozenset(frozenset(((rtop, c), (rbot, c))) for c in L) if cross else frozenset()
        for B, b in byL[L]:
            npairs += 1
            lg = legal(a, b)
            if lg != glue_ok(to_engine(a), to_engine(b)): code_disagree += 1
            path = is_st_path(A | B | X, n)
            if lg != path: bad += 1
            legal_pairs += lg
    paths = st_paths(n)
    # every path splits into a legal pair, and the split recovers it
    topset = set(topd); botset = set(botd)
    for P in paths:
        A = P & set(frozenset(e) for e in top); B = P & set(frozenset(e) for e in bot)
        assert A in topset and B in botset
        assert legal(state(A, n, rtop, s), state(B, n, rbot, t))
    print(f'n={n}: top drawings={len(topd)} bottom drawings={len(botd)} '
          f'states top={len(tops)} bottom={len(bots)} same-L pairs={npairs} '
          f'legal={legal_pairs} paths={len(paths)} '
          f'legal!=path:{bad} legal!=glue_ok:{code_disagree}')

for n in map(int, sys.argv[1:]):
    check(n)
