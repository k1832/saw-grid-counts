"""Frontier (mate-based) DP for corner-to-corner self-avoiding paths on a grid.

Codes per frontier slot (slot = column of the currently active vertex):
  'F'  : degree 0, non-terminal
  'T'  : terminal (s or t), degree 0
  'E'  : endpoint of an open fragment whose other end is a terminal
  int j: endpoint of an open fragment whose other end is frontier slot j
  'D'  : done (degree 2, or terminal with its single edge)
  'X'  : inert (left frontier in last row)
'ACC' is an absorbing pseudo-state accumulating completed-path weight.
"""
from collections import defaultdict

F, T, E, D, X = 'F', 'T', 'E', 'D', 'X'
ACC = 'ACC'


def try_take_right(st, i, j):
    a, b = st[i], st[j]
    if a in (D, X) or b in (D, X):
        return None
    if isinstance(a, int) and a == j:      # would close a cycle
        return None
    s = list(st)

    def side(pos):
        code = s[pos]
        if code == F:
            return ('pos', pos)
        if code in (T, E):
            s[pos] = D
            return ('term',)
        m = code
        s[pos] = D
        return ('pos', m)

    ea, eb = side(i), side(j)
    if ea[0] == 'pos' and eb[0] == 'pos':
        pa, pb = ea[1], eb[1]
        s[pa], s[pb] = pb, pa
    elif ea[0] == 'pos':
        s[ea[1]] = E
    elif eb[0] == 'pos':
        s[eb[1]] = E
    else:  # term + term -> path complete iff nothing else is dangling
        for code in s:
            if code not in (F, D, X):
                return None
        return 'COMPLETE'
    return tuple(s)


def try_take_down(st, c, new_is_term):
    a = st[c]
    if a in (F, D, X):                     # old vertex would leave with odd degree
        return None
    s = list(st)
    if a in (T, E):
        ea = ('term',)
    else:
        ea = ('pos', a)
    if new_is_term:
        if ea[0] == 'term':
            s[c] = D
            for k, code in enumerate(s):
                if k != c and code not in (F, D, X):
                    return None
            return 'COMPLETE'
        s[ea[1]] = E
        s[c] = D
    else:
        if ea[0] == 'term':
            s[c] = E
        else:
            m = ea[1]
            s[m] = c
            s[c] = m
    return tuple(s)


def sweep(nrows, ncols, terminals, mod=None, keep_last_row=False,
          collect_transitions=False, last_row_rights=True):
    init = tuple(T if (0, c) in terminals else F for c in range(ncols))
    states = {init: 1}
    layers = [] if collect_transitions else None

    def step(branch_fn):
        """branch_fn(state) -> list of successor states (with weight 1 each)."""
        new = {}
        trans = defaultdict(list) if collect_transitions else None
        for st, cnt in states.items():
            succs = [ACC] if st == ACC else branch_fn(st)
            for ns in succs:
                v = new.get(ns, 0) + cnt
                new[ns] = v % mod if mod else v
            if collect_transitions:
                trans[st] = succs
        if collect_transitions:
            layers.append(dict(trans))
        return new

    for r in range(nrows):
        for c in range(ncols):
            if c < ncols - 1 and (r < nrows - 1 or last_row_rights):
                def right(st, i=c, j=c + 1):
                    out = [st]                       # skip
                    ns = try_take_right(st, i, j)
                    if ns == 'COMPLETE':
                        out.append(ACC)
                    elif ns is not None:
                        out.append(ns)
                    return out
                states = step(right)
            if r < nrows - 1:
                nit = (r + 1, c) in terminals
                def down(st, c=c, nit=nit):
                    out = []
                    if st[c] in (F, D):              # skip: old leaves cleanly
                        s = list(st)
                        s[c] = T if nit else F
                        out.append(tuple(s))
                    ns = try_take_down(st, c, nit)
                    if ns == 'COMPLETE':
                        out.append(ACC)
                    elif ns is not None:
                        out.append(ns)
                    return out
                states = step(down)
            else:                                    # last row: vertex leaves
                if not keep_last_row:
                    def leave(st, c=c):
                        if st[c] in (F, D):
                            s = list(st)
                            s[c] = X
                            return [tuple(s)]
                        return []
                    states = step(leave)
    ans = states.get(ACC, 0)
    return ans, states, layers


def count_paths(N, mod=None):
    """OEIS A007764: a(N) = corner-to-corner SAPaths on (N+1)x(N+1) vertices."""
    n = N + 1
    ans, _, _ = sweep(n, n, {(0, 0), (n - 1, n - 1)}, mod=mod)
    return ans
