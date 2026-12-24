import os
ROOT=os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)),'../../../..'))
import re
from collections import Counter
t=open(ROOT+'/aion-server/game-server/data/static_data/skills/skill_templates.xml',errors='replace').read()
tree=set(re.findall(r'skillId="(\d+)"',open(ROOT+'/aion-server/game-server/data/static_data/skill_tree/skill_tree.xml').read()))
st=set(re.findall(r'\S+',' '.join(re.findall(r'target_status="([^"]*)"',t)))); print(st)
c=Counter();h=Counter()
for m in re.finditer(r'<skill_template ([^>]*?)>(.*?)</skill_template>',t,re.S):
    i=re.search(r'skill_id="(\d+)"',m[1])[1]
    if i not in tree: continue
    nm=re.search(r'name="([^"]*)"',m[1])[1]; sub=re.search(r'skillsubtype="(\w+)"',m[1]); sub=sub and sub[1]
    y=re.search(r'target_status="([^"]*)"',m[2])
    if y: c[(re.search(r'first_target="(\w+)"',m[2])[1],sub,y[1],nm)]+=1
    if re.search(r'<(root|sleep) ',m[2]) and sub=='DEBUFF':
        h[(nm,tuple(re.findall(r'^\t\t\t<(\w+)',re.search(r'<effects>(.*?)</effects>',m[2],re.S)[1],re.M)),tuple(re.findall(r'<chain [^>]*>',m[2])))]+=1
for k,v in sorted(c.items(),key=str): print(k,v)
print('--holds'); [print(k,v) for k,v in h.items()]
