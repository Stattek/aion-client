import botlog
LOG=botlog.take_log()
import re
from collections import Counter,defaultdict
def sec(x): h,m,s=x.split(':'); return int(h)*3600+int(m)*60+float(s)
ev=defaultdict(list)
for l in botlog.lines(LOG):
    m=re.match(r'\S+T(\S+?)Z\s+\w+\s+bot\{n=(\d+)[^}]*\}:?\s*(.*)',l)
    if m: ev[m[2]].append((sec(m[1]),m[3]))
N=r'(-?[\d.]+)'
P=re.compile(r'\b(from|me|position)=(?:Position \{ x: '+N+', y: '+N+r'|[\(\[]'+N+', '+N+')')
lv={};pos=defaultdict(list);tgt=defaultdict(list);grp=defaultdict(list);fol=defaultdict(list);other=defaultdict(list);ug=set();agg=defaultdict(list);solo=defaultdict(list)
for n,e in ev.items():
    for t,s in e:
        x=re.match(r'character .*level=(\d+)',s)
        if x: lv[n]=int(x[1])
        if s.startswith('group leader='): grp[n].append((t,set(re.findall(r'n=(\d+)\)',s))))
        x=P.search(s)
        if x: g=[float(v) for v in x.groups()[1:] if v]; pos[n].append((t,*g[:2]))
        x=re.search(r'following the leader distance=([\d.]+)',s)
        if x: fol[n].append((t,float(x[1])))
        if "travelling to the leader's map" in s: other[n].append(t)
        if 'under-geared' in s: ug.add(n)
        if 'solo quest: stepping' in s: solo[n].append((t,1))
        if 'back from a solo quest' in s: solo[n].append((t,0))
        x=re.search(r"\b(?:target|npc|corpse|object_id|killer)=(\d+)\b",s)
        if x and int(x[1])>30 : tgt[n].append((t,x[1],s[:20]))
        x=re.search(r"aggro'd.*npc=(\d+)",s)
        if x: agg[n].append((t,x[1]))
    pos[n].sort()
c=Counter();h=Counter();ga=Counter();sol=0;tot=0
for n in ev:
    if lv.get(n,0)<40 or n in('517','549','567'): continue
    for t,s in ev[n]:
        if 'killed by' not in s: continue
        tot+=1
        g=[r for r in grp[n] if r[0]<=t]; mem=g[-1][1] if g else set()
        q=[v for tt,v in solo[n] if tt<=t]; sol+=bool(q and q[-1])
        mine={i for tt,i,_ in tgt[n] if t-30<=tt<=t}|{i for tt,i in agg[n] if t-30<=tt<=t}
        helped=[o for o in mem if mine&{i for tt,i,_ in tgt[o] if t-30<=tt<=t+5}]
        h['helped' if helped else 'nobody else touched its monsters']+=1
        near=bool(helped);far=set()
        mp=[r for r in pos[n] if t-180<=r[0]<=t]
        for o in mem:
            best=None
            for a in mp[-8:]:
                for b in pos[o]:
                    if abs(b[0]-t)<=180:
                        d=((a[1]-b[1])**2+(a[2]-b[2])**2)**.5; slack=7*((t-a[0])+abs(t-b[0]))
                        if d+slack<=60: near=True
                        if d-slack>60: far.add(o)
        f=[r for r in fol[n] if t-60<=r[0]<=t]
        if f:
            if f[-1][1]<=40: near=True
        # someone else's distance unknown; leader far counts only for the leader
        k='no group' if not mem else 'near' if near else 'every member provably >60 m' if len(far)==len(mem) else 'some provably far, none near' if far or f or [1 for x in other[n] if t-90<=x<=t] else 'unknown'
        c[k]+=1
        a=len({i for tt,i in agg[n] if t-30<=tt<=t}); ga[('under-geared' if n in ug else 'geared','2+' if a>=2 else '0-1')]+=1
print(tot,c);print(h);print('stepped away for a solo quest',sol);print(ga);print(sorted(ug&{n for n in lv if lv[n]>=40}))
