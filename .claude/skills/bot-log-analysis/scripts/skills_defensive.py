import os
ROOT=os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)),'../../../..'))
import re
from collections import Counter,defaultdict
t=open(ROOT+'/aion-server/game-server/data/static_data/skills/skill_templates.xml',errors='replace').read()
tree=set(re.findall(r'skillId="(\d+)"',open(ROOT+'/aion-server/game-server/data/static_data/skill_tree/skill_tree.xml').read()))
E=defaultdict(set);S=defaultdict(set)
for m in re.finditer(r'<skill_template ([^>]*?)>(.*?)</skill_template>',t,re.S):
    g=lambda k,s=m[1]:(re.search(k+r'="([^"]*)"',s) or [0,''])[1]
    if g('skill_id') not in tree or g('skillsubtype')!='BUFF' or g('activation')!='ACTIVE' or not re.search(r'first_target="(ME|TARGETORME)"',m[2]): continue
    e=re.search(r'<effects>(.*?)</effects>',m[2],re.S)
    if not e: continue
    if max([int(x) for x in re.findall(r'duration2?="(\d+)"',e[1])]+[0])>=300000: continue
    for x in re.findall(r'^\t\t\t<(\w+)',e[1],re.M): E[x].add(g(' name'))
    for l in re.findall(r'<change ([^>]*)',e[1]):
        st=re.search(r'stat="(\w+)"',l)[1]; v=re.search(r'value="(-?\d+)"',l); S[(st,'-' if v and v[1][0]=='-' else '+')].add(g(' name'))
for d in(E,S):
    for k,v in sorted(d.items(),key=str): print(k,sorted(v)[:9])
    print('---')
