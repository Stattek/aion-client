import botlog
LOG=botlog.take_log()
import re
from collections import Counter,defaultdict
def sec(x): h,m,s=x.split(':'); return int(h)*3600+int(m)*60+float(s)
lv={};cls={};mapof={};grp={};pos={};last={};out=Counter();alone=Counter();pot=defaultdict(Counter);inter=Counter();casts=Counter();lead=Counter();D=[];rest={};hpst=[]
names={}
for l in botlog.lines(LOG):
    m=re.match(r'\S+T(\S+?)Z\s+\w+\s+bot\{n=(\d+)[^}]*\}:?\s*(.*)',l)
    if not m: continue
    t,n,s=sec(m[1]),m[2],m[3]
    x=re.match(r'character .*level=(\d+).*class=(\d+).*map=(\d+)',s)
    if x: lv[n]=int(x[1]);cls[n]=int(x[2]);mapof[n]=x[3]
    if re.match(r'group leader=',s): grp[n]=(set(re.findall(r'n=(\d+)\)',s)),'leader=true' in s)
    x=re.search(r'(?:from|me)=Position \{ x: ([\d.]+), y: ([\d.]+)',s) or re.search(r'from=\((\d+), (\d+)\)',s)
    if x: pos[n]=(float(x[1]),float(x[2]),t)
    x=re.search(r'following the leader distance=([\d.]+)',s)
    if x: last[n]=(float(x[1]),t)
    if lv.get(n,0)>=40:
        x=re.search(r'using a consumable.*name=(.*?) kind=(\w+) hp=(\d+)',s)
        if x: pot[x[2]][x[1]]+=1; hpst.append(int(x[3]))
        if 'cast skill' in s: casts[cls[n]]+=1
        if 'msg_id=1300023' in s: inter[cls[n]]+=1
    if 'killed by' in s and lv.get(n,0)>=40 and n not in('517','549','567'):
        g,ld=grp.get(n,(set(),False)); f=last.get(n)
        near=None
        if f and t-f[1]<60: near=f[0]
        hp=[lv.get(o) for o in g]; heal=any(cls.get(o) in(10,11) for o in g)
        D.append((n,cls[n],len(g),ld,None if near is None else int(near),heal))
print('deaths',len(D),'leader/driver',Counter(d[3] for d in D),'group size',Counter(d[2]+1 for d in D),'healer in group',Counter(d[5] for d in D))
print('distance to leader in last 60 s',Counter('unknown' if d[4] is None else '<30' if d[4]<30 else '30-100' if d[4]<100 else '100+' for d in D))
print('casts',casts,'msg 1300023',inter); print('potions',{k:v.most_common(6) for k,v in pot.items()}); print('hp% when drinking, median',sorted(hpst)[len(hpst)//2] if hpst else None, 'uses',len(hpst))
print(Counter(d[0] for d in D))
