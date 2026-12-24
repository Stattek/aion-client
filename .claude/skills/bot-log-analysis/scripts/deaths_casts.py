import botlog
LOG=botlog.take_log()
import re
from collections import Counter,defaultdict
def sec(x): h,m,s=x.split(':'); return int(h)*3600+int(m)*60+float(s)
ev=defaultdict(list)
for l in botlog.lines(LOG):
    m=re.match(r'\S+T(\S+?)Z\s+\w+\s+bot\{n=(506|518|530|536)[^}]*\}:?\s*(.*)',l)
    if m: ev[m[2]].append((sec(m[1]),m[3]))
C=Counter(); first=[]; follow=Counter()
for n,e in ev.items():
    lastd=0
    for i,(t,s) in enumerate(e):
        if 'killed by' not in s: continue
        w=[(a,b) for a,b in e[max(0,i-400):i] if t-a<25 and a>lastd]; lastd=t
        ag=[a for a,b in w if "aggro'd" in b]
        casts=[(a,re.search(r'name="(.*?)" hit=\d+ cast=(\d+)',b),b) for a,b in w if 'cast skill' in b]
        casts=[(a,y[1],int(y[2]),'Me' if 'target=Me' in b else 'E') for a,y,b in casts if y]
        canc=sum('1300023' in b for a,b in w)
        timed=sum(c[2]>0 for c in casts)
        C['deaths']+=1;C['timed']+=timed;C['canc']+=canc
        k='multi' if len(ag)>1 else 'single' if ag else 'none'
        C[k]+=1;C[k+'_timed']+=timed;C[k+'_canc']+=canc
        for j,c in enumerate(casts):
            if c[1] in('Root','Curse of Roots'):
                C['hold_'+k]+=1
                nx=[x for x in casts[j+1:] if x[3]=='E']
                follow['damage next within 4s' if nx and nx[0][0]-c[0]<4 else 'none']+=1
        print(n,round(t),k,len(ag),'canc',canc,' '.join('%s%s@%.0f'%(c[1],'(%d)'%c[2] if c[2] else '',c[0]-t) for c in casts)[:330])
print(C,follow)
