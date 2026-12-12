import json, datetime as dt, sys
d=json.load(open(sys.argv[1]))
T0=dt.datetime(2026,8,31,tzinfo=dt.timezone.utc)
def x(s): return (dt.datetime.fromisoformat(s)-T0).total_seconds()/86400
f=lambda v: '%.2f'%v
L=[]
a25s,a25e=x(d['a25'][0]),x(d['a25'][1])
hs,he=x(d['ham_desktop'][0]),x(d['ham_desktop'][1])
a26s,a26e=x(d['a26'][0]),x(d['a26'][1]); a26t=min(x(v) for k,v in d['a26_pass_starts'].items() if int(k)>=2)
cs,ce=x(d['a27cloud'][0]),x(d['a27cloud'][1])
h1s=x(d['a27hel1'][0]); h1=[x(v) for v in d['a27hel1'][1]]
h2s=x(d['ham28hel2'][0]); h2=[x(v) for v in d['ham28hel2'][1]]
def bar(a,b,y,style='meas'): return f"\\filldraw[{style}] ({f(a)},{y}) rectangle ({f(b)},{y+4});"
def ticks(xs,y): return '\n'.join(f"\\draw[tick] ({f(t)},{y}) -- ({f(t)},{y+4});" for t in xs)
L.append("%% ---- generated: every coordinate is days after 31 Aug 2026 00:00 UTC, from")
L.append("%% ---- the committed records (see the comment above the figure)")
# row A: desktop
L.append(bar(a25s,a25e,52)); L.append(bar(hs,he,52))
L.append("\\node[tny, anchor=south west] at (0,56.6) {the desktop: $\\sawcount{25}$, one pass (1 Sept), and the Hamiltonian terms in memory (6--7 Sept)};")
# row B: a(26)
L.append(bar(a26s,a26e,42)); L.append(f"\\draw[tick] ({f(a26t)},42) -- ({f(a26t)},46);")
L.append(f"\\node[tny, anchor=south west] at ({f(a26s)},46.6) {{$\\sawcount{{26}}$: ten passes on nine cloud machines}};")
L.append(f"\\node[tny, anchor=west] at ({f(a26e+0.3)},44) {{last pass attested 7 Sept}};")
# row C: abandoned cloud a(27)
L.append(bar(cs,ce,32,'aband'))
L.append(f"\\node[tny, anchor=south west] at ({f(cs)},36.6) {{$\\sawcount{{27}}$: the abandoned cloud attempt, six cloud machines}};")
L.append(f"\\node[tny, anchor=west] at ({f(ce+0.3)},34) {{last logged 11 Sept}};")
# row D: a(27) on the dedicated server
L.append(bar(h1s,h1[-1],22)); L.append(ticks(h1[:-1],22))
L.append(f"\\node[tny, anchor=south west] at ({f(h1s)},26.6) {{$\\sawcount{{27}}$: ten passes on the $\\sawcount{{27}}$ server}};")
L.append(f"\\node[tny, anchor=west] at ({f(h1[-1]+0.3)},24) {{23 Oct}};")
# row E: A003763(14)
L.append(bar(h2s,h2[-1],12)); L.append(ticks(h2[:-1],12))
L.append(f"\\node[tny, anchor=south west] at ({f(h2s)},16.6) {{\\seq{{A003763}}(14): eight passes on the \\seq{{A003763}}(14) server}};")
L.append(f"\\node[tny, anchor=west] at ({f(h2[-1]+0.3)},14) {{17 Oct}};")
print('\n'.join(L))
print("%% computed:", {k:f(v) for k,v in dict(a25s=a25s,a25e=a25e,hs=hs,he=he,a26s=a26s,a26t=a26t,a26e=a26e,cs=cs,ce=ce,h1s=h1s,h1e=h1[-1],h2s=h2s,h2e=h2[-1]).items()})
