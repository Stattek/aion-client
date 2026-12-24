import botlog
LOG=botlog.take_log()
import re,sys
from collections import Counter,defaultdict
def sec(x): h,m,s=x.split(':'); return int(h)*3600+int(m)*60+float(s)
lv={};cls={};ev=defaultdict(list)
for l in botlog.lines(LOG):
    m=re.match(r'\S+T(\S+?)Z\s+\w+\s+bot\{n=(\d+)[^}]*\}:?\s*(.*)',l)
    if m: ev[m[2]].append((sec(m[1]),m[3]))
pos=defaultdict(list);npc=defaultdict(list);act=defaultdict(list);grp=defaultdict(list);maps=defaultdict(list);fol=defaultdict(list);rev=defaultdict(list)
for n,e in ev.items():
    for t,s in e:
        x=re.match(r'character .*level=(\d+).*class=(\d+).*map=(\d+)',s)
        if x: lv[n]=int(x[1]);cls[n]=int(x[2]);maps[n].append((t,x[3]))
        if s.startswith('group leader='): grp[n].append((t,set(re.findall(r'n=(\d+)\)',s)),'leader=true' in s))
        x=re.search(r'(?:from|me|position)=(?:Position \{ x: ([\d.]+), y: ([\d.]+)|\((\d+), (\d+)\)|\[([\d.]+), ([\d.]+))',s)
        if x and 'hunting spot' not in s:
            g=[float(v) for v in x.groups() if v]; pos[n].append((t,g[0],g[1]))
        x=re.search(r'\bmap=(\d+)',s)
        if x and ('leader' in s or 'broker' in s or 'entered' in s or 'merchant' in s): maps[n].append((t,x[1]))
        x=re.search(r'following the leader distance=([\d.]+)',s)
        if x: fol[n].append((t,float(x[1])))
        for y in re.findall(r'(?:\bnpc|target|corpse|killer)=(\d{4,6})\b',s):
            if not re.search(r'npc=(2|7|8)\d{5}\b',s) and 'level=1 target' not in s or 'cast' not in s: npc[n].append((t,y))
        if re.search(r"hunting|aggro'd|cast skill|looting|sitting|travelling|quest task|walking to|going to|following",s): act[n].append((t,re.sub(r'=.*','',s)[:40]))
W=float(sys.argv[1]) if len(sys.argv)>1 else 45
near=lambda L,t,w: [r for r in L if t-w<=r[0]<=t+w/3]
rows=[]
for n in ev:
    if lv.get(n,0)<40 or n in('517','549','567'): continue
    for t,s in ev[n]:
        if 'killed by' not in s: continue
        g=[r for r in grp[n] if r[0]<=t]; mem=g[-1][1] if g else set()
        mine={y for _,y in near(npc[n],t,W)}
        shared=[o for o in mem if mine&{y for _,y in near(npc[o],t,W)}]
        mp=[r for r in pos[n] if t-W<=r[0]<=t]; dist={}
        for o in mem:
            op=[r for r in pos[o] if abs(r[0]-t)<=W]
            if mp and op:
                a=mp[-1];b=min(op,key=lambda r:abs(r[0]-a[0])); dist[o]=((a[1]-b[1])**2+(a[2]-b[2])**2)**.5
        f=[r for r in fol[n] if t-W<=r[0]<=t]
        rows.append((n,t,len(mem),shared,{o:int(d) for o,d in dist.items()},int(f[-1][1]) if f else None,len(mine),Counter(a for _,a in near(act[n],t,W)).most_common(3)))
def verdict(r):
    if r[2]==0: return 'no group'
    if r[3] or any(d<40 for d in r[4].values()): return 'member near'
    if r[5] is not None: return 'leader <40' if r[5]<40 else 'leader far, nobody seen'
    if r[4] and len(r[4])>=r[2]: return 'all placed far'
    if r[4]: return 'some placed, far'
    return 'no shared monster, unplaced'
c=Counter(verdict(r) for r in rows); print(len(rows),c)
print('members near when any',Counter(len(r[3]) for r in rows))
by=defaultdict(Counter)
for r in rows: by[r[0]][verdict(r)]+=1
for n in by: print(n,'cls',cls[n],dict(by[n]))
for r in rows[::6]: print(r)
# when did the group's others do anything, and maps
print('maps last known',Counter((next((m for tt,m in reversed(maps[r[0]]) if tt<=r[1]),None)) for r in rows))
