"""Derive every date of fig:timeline from committed records. Prints UTC times.
In the public copy, bounds taken from commit times print as null (see git_time)."""
import re, subprocess, datetime as dt, glob, json, sys
import os
R = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
UTC=dt.timezone.utc
def resolve(rev):
    """Return rev, or, if this repository lacks it, the public commit COMMIT-MAP.txt maps it to.
    The artifacts name commits of the private working history; the public copy maps them."""
    if subprocess.run(['git','-C',R,'cat-file','-e',rev+'^{commit}'],capture_output=True).returncode==0: return rev
    for l in open(f'{R}/COMMIT-MAP.txt'):
        f=l.split()
        if f and not f[0].startswith('#') and f[0].startswith(rev): return f[1]
    raise KeyError(f'{rev}: not a commit here and not in COMMIT-MAP.txt')
RELEASE_DAY = dt.datetime(2026,12,12,tzinfo=UTC)
def git_time(rev):
    """Commit time of rev, or None in the public copy, where every commit carries the
    release day instead of its real time.  The paper's figure keeps the bounds that were
    derived from the real commit times of the private history."""
    t=subprocess.check_output(['git','-C',R,'show','-s','--format=%cI',resolve(rev)]).decode().strip()
    t=dt.datetime.fromisoformat(t).astimezone(UTC)
    return None if t==RELEASE_DAY else t
def ban(s):  # "Fri Sep 18 01:54:44 PM UTC 2026"
    s=' '.join(s.split())
    for f in ('%a %b %d %I:%M:%S %p UTC %Y','%a %b %d %H:%M:%S UTC %Y'):
        try: return dt.datetime.strptime(s,f).replace(tzinfo=UTC)
        except ValueError: pass
    raise ValueError(s)
out={}
# 1. desktop a(25) pass: wall clock in the log; finished before the commit that reported it
log=open(f'{R}/artifacts/a25/a25-desktop.log').read()
wall=float(re.search(r'wall clock\s+([0-9.]+) s',log).group(1))
c=git_time('95fe406')
out['a25']=(c and c-dt.timedelta(seconds=wall), c, 'end = commit 95fe406 time (upper bound); start = end - wall clock %.1f s'%wall)
# Hamiltonian in-memory desktop runs
hr=re.findall(r'\(((?:Mon|Tue|Wed|Thu|Fri|Sat|Sun)[^)]*UTC 2026)\)', open(f'{R}/artifacts/ham-records.log').read())
hs=[ban(x) for x in hr]; out['ham_desktop']=(min(hs),max(hs),'ham-records.log banners')
# 2. a(26): earliest possible start of each pass = commit time of the code its first run record names
starts={}
for m in sorted(glob.glob(f'{R}/artifacts/a26/p*/pass*.manifest')):
    first=open(m).read().split('\n')[1]
    sha=re.search(r'git=([0-9a-f]+)',first).group(1)
    p=int(re.search(r'pass(\d+)\.manifest',m).group(1))
    starts[p]=git_time(sha)
fw=open(f'{R}/artifacts/fleet-watch.log').read().splitlines()
harv=[l for l in fw if 'harvested to artifacts/a26/p1' in l][0]
a26_end=dt.datetime.fromisoformat(harv[:19]+'+00:00')
known=[v for v in starts.values() if v]
out['a26']=(min(known) if known else None, a26_end, 'start >= commit of the code in pass 0 first run; end = harvest of passes 0-1 in fleet-watch.log')
out['a26_pass_starts']={k:(v.isoformat() if v else None) for k,v in sorted(starts.items())}
# 3. abandoned cloud a(27)
q=[l for l in fw if re.match(r'\S+ saw-q\d',l)]
out['a27cloud']=(git_time('e3e89eb'), dt.datetime.fromisoformat(q[-1][:19]+'+00:00'), 'launcher commit e3e89eb; last saw-q line in fleet-watch.log; first saw-q line '+q[0][:20])
# 4. a(27) on hel1: banners of its campaign log (the Hetzner watch log stops before pass 9 is attested)
cl1=open(f'{R}/artifacts/a27/hel1/campaign.log').read()
h1=[ban(x) for x in re.findall(r'=== pass \d+ attested and cleaned \(([^)]*)\) ===',cl1)]
st1=ban(re.search(r'=== pass 0 -> \S+ \(([^)]*)\) ===',cl1).group(1))
out['a27hel1']=(st1,h1)
# 5. A003763(14) on hel2
cl=open(f'{R}/artifacts/ham28/hel2/campaign.log').read()
b=[ban(x) for x in re.findall(r'=== pass \d+ attested and cleaned \(([^)]*)\) ===',cl)]
st=ban(re.search(r'=== pass 0 -> \S+ \(([^)]*)\) ===',cl).group(1))
out['ham28hel2']=(st,b)
def show(x):
    if isinstance(x,dt.datetime): return x.isoformat()
    if isinstance(x,(list,tuple)): return [show(y) for y in x]
    if isinstance(x,dict): return x
    return x
json.dump({k:show(v) for k,v in out.items()}, sys.stdout, indent=1)
