import botlog
LOG=botlog.take_log()
import re
from collections import Counter,defaultdict
def sec(x): h,m,s=x.split(':'); return int(h)*3600+int(m)*60+float(s)
lv={};grp={};ev=defaultdict(list);end=0
for l in botlog.lines(LOG):
    m=re.match(r'\S+T(\S+?)Z\s+(\w+)\s+bot\{n=(\d+)[^}]*\}:?\s*(.*)',l)
    if not m: continue
    t,n,s=sec(m[1]),m[3],m[4]; end=max(end,t)
    x=re.match(r'character .*level=(\d+)',s)
    if x: lv[n]=int(x[1])
    if s.startswith('group leader='): grp[n]=re.findall(r'n=(\d+)\)',s); ev[n].append((t,'G',tuple(grp[n])))
    if s.startswith("driving the group's"): ev[n].append((t,'D',re.search(r'quest=(.*)',s)[1]))
    if s.startswith("following the group's driver"): ev[n].append((t,'F',s[-30:]))
    if s.startswith('quest update'): x=re.search(r'quest=(\d+).*status=(\S+) var0=(\S+)',s); ev[n].append((t,'U',x.groups() if x else s[:80]))
    if s.startswith('quest task'): x=re.search(r'quest=(\d+).*task=(.*)',s); ev[n].append((t,'T',x[1]+' '+x[2][:60]))
# driving spells
sp=[]
for n,e in ev.items():
    cur=None
    for t,k,v in e:
        if k in'DF' or k=='G':
            if k=='G' and cur: continue
            if cur and k!='D': sp.append((n,cur,t)); cur=None
            if k=='D' and cur is None: cur=t
    if cur: sp.append((n,cur,end))
def rep(name,f):
    a=[(b-s,sum(1 for t,k,_ in ev[n] if k=='U' and s<=t<=b)) for n,s,b in sp if f(n)]
    if not a: return
    d=sorted(x for x,_ in a); print(name,'spells',len(a),'median',int(d[len(d)//2]),'max',int(d[-1]),'without update',sum(u==0 for _,u in a),'time without',int(sum(x for x,u in a if not u)),'of',int(sum(d)))
rep('all',lambda n:1); rep('40+',lambda n:lv.get(n,0)>=40); rep('<40',lambda n:lv.get(n,0)<40)
for n in ['505','517','549','513','539','553','567','579','404','510','518','530','506','526','552']:
    print('==',n,lv.get(n)); 
    for t,k,v in ev[n][:400]:
        if k!='T' or True: print('  %02d:%02d'%(int(t//3600),int(t%3600//60)),k,str(v)[:95])
