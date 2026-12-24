import os
ROOT=os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)),'../../../..'))
import re,sys
def attrs(s): return dict(re.findall(r'(\w+)="([^"]*)"',s))
t=open(ROOT+'/aion-server/game-server/data/static_data/skills/skill_templates.xml',errors='replace').read()
from collections import Counter
sk={}
for m in re.finditer(r'<skill_template ([^>]*?)(/>|>(.*?)</skill_template>)',t,re.S):
    a=attrs(m[1]); b=m[3] or ''; p=re.search(r'<properties ([^>]*)',b); p=attrs(p[1]) if p else {}
    e=re.search(r'<effects>(.*?)</effects>',b,re.S); sk[int(a['skill_id'])]=(a,p,re.findall(r'^\t\t\t<(\w+)([^>]*)',e[1] if e else '',re.M),b)
print(Counter(p.get('target_type') for a,p,e,b in sk.values()))
tree=open(ROOT+'/aion-server/game-server/data/static_data/skill_tree/skill_tree.xml',errors='replace').read()
seen={}
for m in re.finditer(r'<skill ([^>]*)',tree):
    a=attrs(m[1]); i=int(a.get('skillId',0))
    if i in sk:
        A,p,e,b=sk[i]; names=[x for x,_ in e]
        if p.get('target_relation')=='ENEMY' and any(x in('root','sleep','fear','paralyze','stun') for x in names) and A['activation']=='ACTIVE' and p.get('first_target')=='TARGET':
            d=[(x,(re.search(r'duration2="(\d+)"',y)or[0,0])[1]) for x,y in e]
            seen[(a.get('classId'),A['name'])]=(i,A['skillsubtype'],A['duration'],A['cooldown'],p.get('target_type'),p.get('first_target_range'),d,'chain' in b and re.findall(r'precategory="(\w+)"',b))
for k,v in sorted(seen.items(),key=str): print(k,v)
