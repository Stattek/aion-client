import botlog
LOG=botlog.take_log()
import re
from collections import Counter,defaultdict
def sec(x): h,m,s=x.split(':'); return int(h)*3600+int(m)*60+float(s)
# drivers that got the wheel back for the same quest at the same var, by group board
turns=defaultdict(list);var={};craft=defaultdict(float);st={};n_err=Counter();dea=Counter();run={};lvl={}
for l in botlog.lines(LOG):
    m=re.match(r'\S+T(\S+?)Z\s+(\w+)\s+bot\{n=(\d+)[^}]*\}:?\s*(.*)',l)
    if not m: continue
    t,n,s=sec(m[1]),m[3],m[4]
    x=re.match(r'character .*level=(\d+)',s)
    if x: lvl[n]=int(x[1])
    x=re.match(r'quest update quest=(\d+).*status=(\S+) .*vars=(\d+)',s)
    if x: var[(n,x[1])]=(x[2],x[3])
    x=re.match(r"driving the group's quests quest=Some\((\d+)\)|driving the group's quests quest=(\d+)",s)
    if x: q=x[1] or x[2]; turns[(n,q)].append((int(t),var.get((n,q))))
    if s.startswith('crafting quest'): st[n]=t
    if re.match('crafted|craft failed',s) and n in st: craft[n]+=t-st.pop(n)
    if s.startswith('going to the broker'): run[n]=t
    if s.startswith('broker visit over'): run.pop(n,None)
    if 'killed by' in s and n in run: dea[n]+=1
rep={k:v for k,v in turns.items() if len(v)>1 and v[-1][1]==v[0][1]}
print('same quest driven again without progress:',len(rep)); 
for k,v in sorted(rep.items(),key=lambda a:-len(a[1]))[:14]: print(k,len(v),'turns over',(v[-1][0]-v[0][0])//60,'min')
print('actual crafting min',{n:round(v/60,1) for n,v in sorted(craft.items(),key=lambda a:-a[1])})
print('deaths on the way to the broker',dea.most_common(14),'sum 40+',sum(v for n,v in dea.items() if lvl.get(n,0)>=40),'all',sum(dea.values()))
