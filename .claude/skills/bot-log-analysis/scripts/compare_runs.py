import botlog
import re,sys
from collections import Counter,defaultdict
def sec(x): h,m,s=x.split(':'); return int(h)*3600+int(m)*60+float(s)
def load(f):
    t0=None; R=defaultdict(list); stats=[]
    for l in botlog.lines(f):
        m=re.match(r'\S+T(\S+?)Z\s+(\w+)\s+(?:bot\{n=(\d+)[^}]*\}:)?\s*(.*)',l)
        if not m: continue
        t=sec(m[1])
        if t0 is None: t0=t
        if m[4].startswith('in_world='): stats.append((t-t0,m[4]))
        if m[3]: R[m[3]].append((t-t0,m[4]))
    return R,stats
D={}
OLD,NEW=botlog.take_log(),botlog.take_log()
for name in (OLD,NEW):
    R,st=load(name); D[name]=R
    at=min(st,key=lambda s:abs(s[0]-3900)); d=dict(re.findall(r'(\w+)=(\d+)',at[1]))
    print(name,'at',int(at[0]/60),'min',{k:d[k] for k in ('kills','deaths','no_path','quest_updates','quests_done','sold','listed','xp','rests','loots','instance_runs')})
    lv={};dead=Counter();killt=Counter();tm={};byq=Counter();task={};tl=Counter()
    for n,e in R.items():
        for t,s in e:
            if t>3900: break
            x=re.match(r'character .*level=(\d+)',s)
            if x: lv[n]=int(x[1])
            x=re.search(r'npc=(\d+) template=(\d+) level=(\d+)',s)
            if x: tm[(n,x[1])]=(x[2],int(x[3]))
            x=re.search(r'fastest: next quest=(\d+)|gear quest first quest=(\d+)|campaign fell behind.*quest=(\d+)',s)
            if x: task[n]=next(g for g in x.groups() if g)
            x=re.search(r'killed by killer=(\d+)',s)
            if x:
                dead[n]+=1; killt[tm.get((n,x[1]))]+=1; byq[(n,task.get(n))]+=1; tl[int(t//600)]+=1
    b=lambda a,z:(sum(c for n,c in dead.items() if a<=lv.get(n,0)<z),sum(a<=v<z for v in lv.values()))
    print('  deaths,bots <30',b(0,30),'30-39',b(30,40),'40+',b(40,99)); print('  top',[(n,lv.get(n),c) for n,c in dead.most_common(12)]); print('  per 10 min',sorted(tl.items())); print('  killers',killt.most_common(8)); print('  bot,quest',byq.most_common(12))
R=D[NEW]
print('GEAR QUEST BOTS')
ug={n for n,e in R.items() if any('under-geared: gear quests first' in s and 'on=true' in s for _,s in e)}
for n in sorted(ug):
    e=R[n]; print(n,'deaths',sum('killed by' in s for _,s in e),'done',sum('quest update' in s and 'status=5' in s for _,s in e))
    for t,s in e:
        if re.search(r'under-geared|equipping item|keeps killing|quest update.*status=5|reward chosen|coin shop on another',s): print('   %d:%02d'%(t//60,t%60),s[:170])
