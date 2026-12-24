import botlog
LOG=botlog.take_log()
import re
from collections import Counter,defaultdict
def sec(x): h,m,s=x.split(':'); return int(h)*3600+int(m)*60+float(s)
lv={};cls={};ev=defaultdict(list)
for l in botlog.lines(LOG):
    m=re.match(r'\S+T(\S+?)Z\s+\w+\s+bot\{n=(\d+)[^}]*\}:?\s*(.*)',l)
    if not m: continue
    s=m[3]; ev[m[2]].append((sec(m[1]),s))
    x=re.match(r'character .*level=(\d+).*class=(\d+)',s)
    if x: lv[m[2]]=int(x[1]); cls[m[2]]=int(x[2])
C=Counter();doing=Counter();buff=[];nm=Counter();lead=Counter();bycls=Counter();since=[];rows=[];grp=Counter()
for n,e in ev.items():
    if lv.get(n,0)<40 or n in('517','549','567'): continue
    lastd=0; ingroup=False
    for i,(t,s) in enumerate(e):
        if s.startswith('group '): ingroup='members=[]' not in s
        if 'killed by' not in s: continue
        w=[(a,b) for a,b in e[max(0,i-150):i] if t-a<30]
        ag=[(a,re.search(r'npc=(\d+) template=(\d+) level=(\d+)',b)) for a,b in w if "aggro'd" in b]
        ag=[(a,x) for a,x in ag if x]
        ids={x[1] for _,x in ag}; C[min(4,len(ids))]+=1
        nm[sum(1 for x in {x[1]:x for _,x in ag}.values() if int(x[3])>=lv[n]-9)]+=1
        nb=sum("choice.target=Me" in b for a,b in w); na=sum("choice.target=Enemy" in b for a,b in w)
        buff.append((nb,na))
        d='following' if any('following the' in b for a,b in w) else 'job/errand' if any('goal=Sell' in b or 'goal=Broker' in b for a,b in w) else 'hunting' if any('hunting' in b for a,b in w) else 'other'
        doing[d]+=1; grp[ingroup]+=1; bycls[cls[n]]+=1; since.append(t-lastd); lastd=t
        rows.append((n,lv[n],cls[n],int(t-(ag[0][0] if ag else t)),len(ids),nb,na,d))
print('deaths',len(rows),'monsters on it',sorted(C.items()),'within 9 levels',sorted(nm.items()))
print('doing',doing,'in group',grp); print('class',bycls.most_common(),'bots',Counter(cls[n] for n in lv if lv[n]>=40))
print('casts last 30 s: on itself avg %.1f, on enemy avg %.1f'%(sum(b for b,_ in buff)/len(buff),sum(a for _,a in buff)/len(buff)), 'no attack skill at all',sum(a==0 for _,a in buff))
print('died <150 s after previous death',sum(x<150 for x in since))
for r in rows[:14]: print(r)
