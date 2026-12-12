"""Per-state check of property (S) of the joining lemma's proof (Appendix A): the sweep's vectors u and y,
projected to the appendix's frontier states, equal the histograms of partial drawings enumerated directly
from the definitions (tools/bruteglue.py), for the top part and for the half-turned bottom part.
Also re-checks the two verdicts drawn in the appendix figure.  Usage: bruteglue_states.py 3 4 5 6 7"""
import os, sys, time
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, ROOT); sys.path.insert(0, os.path.join(ROOT, 'tools'))
from mitm import glue_ok
F, D, E = 'F', 'D', 'E'
sig = (E, 4, F, D, 1)
print('lemma figure panel (b)', glue_ok(sig, (1, 0, F, F, E)), ' panel (c)', glue_ok(sig, (E, 4, F, F, 1)))
argv = sys.argv[1:]; sys.argv = [sys.argv[0]]
import bruteglue as bg
from collections import Counter
from engine import sweep
for n in map(int, argv):
    t = time.time()
    top, cross, bot, rtop, rbot = bg.parts(n)
    s, q = (0, 0), (n - 1, n - 1)
    tops = Counter(bg.state(A, n, rtop, s) for A in bg.drawings(top, n, s, rtop))
    bots = Counter(bg.state(B, n, rbot, q) for B in bg.drawings(bot, n, q, rbot))
    if n % 2:
        _, u, _ = sweep(rtop + 1, n, {s}, keep_last_row=True)
        _, w, _ = sweep(rtop + 1, n, {s}, keep_last_row=True, last_row_rights=False)
    else:
        _, u, _ = sweep(n // 2, n, {s}, keep_last_row=True); w = u
    u.pop('ACC', None); w.pop('ACC', None)
    up = Counter(); wp = Counter()
    for k, v in u.items(): up[bg.proj_engine(k)] += v
    for k, v in w.items(): wp[bg.proj_engine(k)] += v
    print(f'n={n}: (S) top ok={up == tops}  turned-bottom ok={wp == Counter({bg.rev(k, n): v for k, v in bots.items()})}  '
          f'top states={len(tops)} {time.time()-t:.1f}s', flush=True)
