import botlog,sys
import re
from collections import Counter,defaultdict
def sec(x): h,m,s=x.split(':'); return int(h)*3600+int(m)*60+float(s)
for f in sys.argv[1:] or [botlog.take_log()]:
    lv={};trip={};on=Counter();tot=Counter();per=defaultdict(lambda:[0,0]);buff=0;opened=Counter();free=defaultdict(Counter);last={};pack=Counter();ag=defaultdict(dict);tr=Counter();mode={};modeN=Counter();ug=set();ugd=Counter();t0=None
    for l in botlog.lines(f):
        m=re.match(r'\S+T(\S+?)Z.*?n=(\d+)[^}]*\}:?\s*(.*)',l)
        if not m: continue
        t,n,s=sec(m[1]),m[2],m[3]
        t0=t0 or t
        if t-t0>3900: break
        x=re.match(r'character .*level=(\d+)',s)
        if x: lv[n]=int(x[1])
        if 'going to sell' in s: trip[n]=t; tr[n]+=1; free[n][re.search(r'free=(\d+)',s)[1]]+=1
        if re.match(r'selling stacks=',s): trip.pop(n,None); per[n][1]+=1
        x=re.search(r'jobs running=(\S+)',s)
        if x and 'merchant' not in x[1]: trip.pop(n,None)
        if "aggro'd" in s: ag[n][re.search(r'npc=(\d+)',s)[1]]=t
        if 'gear quests first on=true' in s: ug.add(n)
        if 'on=false' in s and 'under-geared' in s: ug.discard(n)
        if 'killed by' in s:
            g='40+' if lv.get(n,0)>=40 else 'under 40'; tot[g]+=1
            if n in ug: ugd[g]+=1
            if n in trip: on[g]+=1; per[n][0]+=1
            pack[min(4,sum(t-a<25 for a in ag[n].values()))]+=1
    print(f,'deaths',dict(tot),'during a merchant trip',dict(on),'deaths of under-geared',dict(ugd),'monsters on it',sorted(pack.items()))
    print('  bot: (deaths on trips, sales, trips)',{n:(v[0],v[1],tr[n]) for n,v in per.items() if v[0]>=3})
