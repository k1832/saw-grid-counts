"""Toy 'certified enumeration': sum-check/GKR-style verification of the
frontier DP for A007764, run modulo a Mersenne prime.

Model: the DP is a chain v_{t+1} = M_t v_t (mod p) of sparse 0/1 matrices
(one per edge-decision step), with the final answer = v_T[ACC].
For each layer (walking backwards) the prover and verifier run a sum-check on
    vhat_{t+1}(z) = sum_{y in {0,1}^m_t} Mhat_t(z, y) * vhat_t(y),
reducing a claim about layer t+1 to a claim about layer t at a random point.
At t=0 the verifier evaluates vhat_0 itself (the known one-hot initial state).

Toy simplification (stated honestly): the verifier evaluates Mhat_t(z, r)
directly from the sparse matrix, so verification here is cheap but not
sublinear in nnz(M). In a real system M's MLE is evaluable in polylog time
from the grid structure (it is a fixed local rule) or via a polynomial
commitment. Soundness of the transcript is what we demonstrate.
"""
import random
from engine import sweep, ACC

P = (1 << 61) - 1  # Mersenne prime


def build_layers(N):
    n = N + 1
    ans, final_states, layers = sweep(n, n, {(0, 0), (n - 1, n - 1)},
                                      mod=P, collect_transitions=True)
    # per-layer state universes and vectors
    unis = []
    cur = sorted(layers[0].keys(), key=repr)
    unis.append(cur)
    vecs = []
    v = {s: 0 for s in cur}
    v[cur[0] if len(cur) == 1 else cur[0]] = 1  # single initial state
    assert len(cur) == 1
    vecs.append(dict(v))
    for t, tr in enumerate(layers):
        nxt_states = sorted({ns for succs in tr.values() for ns in succs},
                            key=repr)
        nv = {s: 0 for s in nxt_states}
        for s, succs in tr.items():
            w = vecs[t].get(s, 0)
            if w:
                for ns in succs:
                    nv[ns] = (nv[ns] + w) % P
        unis.append(nxt_states)
        vecs.append(nv)
    assert vecs[-1].get(ACC, 0) == ans
    return ans, layers, unis, vecs


def nbits(k):
    m = 0
    while (1 << m) < k:
        m += 1
    return max(m, 1)


def chi(bits_val, r):
    """Lagrange basis chi_{bits_val}(r) over F_P, r a list of field elems."""
    out = 1
    for i, ri in enumerate(r):
        bit = (bits_val >> i) & 1
        out = out * (ri if bit else (1 - ri)) % P
    return out


def mle_eval(vec_dense, r):
    return sum(w * chi(idx, r) % P for idx, w in enumerate(vec_dense)
               if w) % P


def sumcheck_layer(A, B, claim, rng):
    """Prove/verify claim == sum_y Ahat(y)*Bhat(y), A,B dense length 2^m.
    Returns (ok, r, A_final, B_final) - final point and evals for the caller
    to cross-check. Prover is honest here unless tables were tampered."""
    m = nbits(len(A))
    A = A + [0] * ((1 << m) - len(A))
    B = B + [0] * ((1 << m) - len(B))
    r = []
    for _ in range(m):
        h = len(A) // 2
        A0, A1 = A[:h], A[h:]
        B0, B1 = B[:h], B[h:]
        p0 = sum(a * b for a, b in zip(A0, B0)) % P
        p1 = sum(a * b for a, b in zip(A1, B1)) % P
        p2 = sum((2 * a1 - a0) * (2 * b1 - b0)
                 for a0, a1, b0, b1 in zip(A0, A1, B0, B1)) % P
        # verifier check: p(0)+p(1) == running claim
        if (p0 + p1) % P != claim:
            return False, r, None, None
        ri = rng.randrange(P)
        r.append(ri)
        # claim <- p(ri) via quadratic interpolation on points 0,1,2
        # p(x) = p0*(x-1)(x-2)/2 - p1*x(x-2) + p2*x(x-1)/2
        inv2 = pow(2, P - 2, P)
        claim = (p0 * (ri - 1) * (ri - 2) % P * inv2
                 - p1 * ri * (ri - 2)
                 + p2 * ri * (ri - 1) % P * inv2) % P
        A = [(a0 + ri * (a1 - a0)) % P for a0, a1 in zip(A0, A1)]
        B = [(b0 + ri * (b1 - b0)) % P for b0, b1 in zip(B0, B1)]
    return True, list(reversed(r)), A[0], B[0]  # LSB-first, matching chi()


def verify_chain(N, seed=0, tamper_layer=None, tamper_state=None):
    ans, layers, unis, vecs = build_layers(N)
    rng = random.Random(seed)
    Tn = len(layers)

    # optional tamper: corrupt one intermediate DP value (prover cheats)
    if tamper_layer is not None:
        s = unis[tamper_layer][tamper_state]
        vecs[tamper_layer][s] = (vecs[tamper_layer][s] + 1) % P

    # initial claim: vhat_T at the ACC index equals the announced answer
    idxT = {s: i for i, s in enumerate(unis[Tn])}
    mT = nbits(len(unis[Tn]))
    z = [((idxT[ACC] >> i) & 1) for i in range(mT)]  # boolean point
    claim = ans
    for t in range(Tn - 1, -1, -1):
        uni_in, uni_out = unis[t], unis[t + 1]
        idx_in = {s: i for i, s in enumerate(uni_in)}
        idx_out = {s: i for i, s in enumerate(uni_out)}
        m_in = nbits(len(uni_in))
        # A[y] = Mhat_t(z, y) = sum_x M[x,y] chi_x(z); B[y] = v_t[y]
        A = [0] * (1 << m_in)
        for s, succs in layers[t].items():
            y = idx_in[s]
            for ns in succs:
                A[y] = (A[y] + chi(idx_out[ns], z)) % P
        Bv = [0] * (1 << m_in)
        for s, w in vecs[t].items():
            Bv[idx_in[s]] = w
        ok, r, Af, Bf = sumcheck_layer(A, Bv, claim, rng)
        if not ok:
            return False, f'sum-check round failed at layer {t}'
        # verifier recomputes Ahat(z, r) from the sparse matrix (toy step)
        Acheck = 0
        for s, succs in layers[t].items():
            cy = chi(idx_in[s], r)
            for ns in succs:
                Acheck = (Acheck + chi(idx_out[ns], z) * cy) % P
        if Acheck != Af:
            return False, f'matrix MLE mismatch at layer {t}'
        # reduced claim: vhat_t(r) == Bf ; recurse with z <- r
        claim, z = Bf, r
    # base: verifier evaluates the known one-hot initial vector itself
    v0 = mle_eval([1], z[:nbits(1)])
    # initial universe has exactly 1 state -> vhat_0(z) = chi_0(z)
    v0 = chi(0, z)
    if v0 != claim:
        return False, 'initial-vector check failed'
    return True, f'answer {ans} certified through {Tn} layers'


if __name__ == '__main__':
    import time
    t = time.time()
    ok, msg = verify_chain(3)
    print('honest prover, N=3 :', ok, '-', msg, f'({time.time()-t:.1f}s)')
    t = time.time()
    ok, msg = verify_chain(3, tamper_layer=14, tamper_state=2)
    print('tampered DP, N=3  :', ok, '-', msg, f'({time.time()-t:.1f}s)')
