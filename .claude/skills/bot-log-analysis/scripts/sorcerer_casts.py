import botlog
LOG=botlog.take_log()
import re
from collections import Counter,defaultdict
def sec(x): h,m,s=x.split(':'); return int(h)*3600+int(m)*60+float(s)
ev=defaultdict(list);info={}
for l in botlog.lines(LOG):
    m=re.match(r'\S+T(\S+?)Z\s+\w+\s+bot\{n=(\d+)[^}]*\}:?\s*(.*)',l)
    if not m: continue
    ev[m[2]].append((sec(m[1]),m[3]))
    x=re.match(r'character .*level=(\d+).*class=(\d+)',m[3])
    if x: info[m[2]]=(int(x[1]),int(x[2]))
sorc=[n for n,(l,c) in info.items() if c==7 and l>=40]; print(sorc)
tot=Counter();can=Counter();mc=Counter();d_can=Counter();d_tot=Counter();deaths=0;lens=[]
for n in sorc:
    e=ev[n]; lastc=None
    for i,(t,s) in enumerate(e):
        x=re.search(r'cast skill=(\d+) name="(.*?)" hit=(\d+) cast=(\d+)',s)
        if x: lastc=(t,x[2],int(x[4])); tot[(x[2],int(x[4]))]+=1
        if 'msg_id=1300023' in s and lastc: can[(lastc[1],lastc[2])]+=1
        if 'killed by' in s:
            deaths+=1; w=[(a,b) for a,b in e[max(0,i-200):i] if t-a<25]
            ag={re.search(r'npc=(\d+)',b)[1] for a,b in w if "aggro'd" in b}; mc[len(ag)]+=1
            for a,b in w:
                y=re.search(r'name="(.*?)" hit=\d+ cast=(\d+)',b)
                if 'cast skill' in b and y: d_tot[(y[1],int(y[2]))]+=1
                if '1300023' in b: d_can['c']+=1
print('deaths',deaths,'monsters',sorted(mc.items()),'cancels in death fights',d_can)
print('all casts by skill (n, canceled)'); [print('  ',k,v,can[k]) for k,v in tot.most_common(45)]
print('in death fights'); [print('  ',k,v) for k,v in d_tot.most_common(30)]
