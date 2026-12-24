import botlog
LOG=botlog.take_log()
import re
from collections import Counter,defaultdict
def sec(x): h,m,s=x.split(':'); return int(h)*3600+int(m)*60+float(s)
last={};gap=defaultdict(list);un=Counter();res=Counter()
for l in botlog.lines(LOG):
    m=re.match(r'\S+T(\S+?)Z\s+\w+\s+bot\{n=(\d+)[^}]*\}:?\s*(.*)',l)
    if not m: continue
    t=sec(m[1]);n=m[2];s=m[3]
    x=re.search(r'cast skill=(\d+) name="(.*?)"',s)
    if x:
        if n in last: gap[last[n][1]].append(t-last[n][0])
        last[n]=(t,x[2]); res[x[2]]+=1
    if 'no SM_CASTSPELL_RESULT' in s or '3 unanswered' in s:
        k=re.search(r'skill=(\d+)',s); un[(k[1],last.get(n,(0,'?'))[1])]+=1
for k in('Remove Shock I','Empyrean Wisdom','Illusion','Flame Cage','Root'):
    g=sorted(gap[k]); print(k,len(g),'median gap',g[len(g)//2] if g else None)
for k,v in un.most_common(25): print(k,v,'of',res[k[1]])
print('--- instant casts by median gap to the next')
rows=[(sorted(g)[len(g)//2],k,len(g)) for k,g in gap.items() if len(g)>=20]
for r in sorted(rows,reverse=True)[:22]: print('%.1f %s n=%d'%r)
print('--- share of gaps over 2.9 s')
tot=0
for k in('Remove Shock I','Springing Slice','Crashing Blow','Crashing Wind Strike','Soul Crush','Resonance Haze','Crippling Cut','Pitiless Blow','Break Power','Final Strike','Flame Cage'):
    g=gap[k]; print(k,len(g),sum(2.9<=x<=4.5 for x in g))
