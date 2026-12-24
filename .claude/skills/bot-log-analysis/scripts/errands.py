import botlog
LOG=botlog.take_log()
import re
from collections import Counter,defaultdict
def sec(x): h,m,s=x.split(':'); return int(h)*3600+int(m)*60+float(s)
ev=defaultdict(list);lv={}
for l in botlog.lines(LOG):
    m=re.match(r'\S+T(\S+?)Z\s+(\w+)\s+bot\{n=(\d+)[^}]*\}:?\s*(.*)',l)
    if not m: continue
    t,n,s=sec(m[1]),m[3],m[4]
    x=re.match(r'character .*level=(\d+)',s)
    if x: lv[n]=int(x[1])
    if re.search(r'going to the broker|broker visit over|going to sell|sold loot|sale over|killed by|no broker|merchant out|broker out|jobs running|giving up the',s): ev[n].append((t,s))
stuck=[]
for n,e in ev.items():
    b=[(t,s) for t,s in e if 'going to the broker' in s or 'broker visit over' in s]
    s0=[(t,s) for t,s in e if 'going to sell' in s]
    d=sum('killed by' in s for _,s in e)
    j=[re.search(r'running=(\S+(?: \w+)?"?\)?|None)',s)[1] for _,s in e if 'jobs running' in s]
    print(n,lv.get(n),'deaths',d,'broker trips',sum('going' in s for _,s in b),'visits',sum('over' in s for _,s in b),'sell',len(s0),Counter(j).most_common(3))
