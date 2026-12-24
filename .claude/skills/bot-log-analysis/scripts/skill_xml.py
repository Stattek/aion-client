import os
ROOT=os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)),'../../../..'))
import re,sys
t=open(ROOT+'/aion-server/game-server/data/static_data/skills/skill_templates.xml',errors='replace').read()
for i in sys.argv[1:]:
    m=re.search(r'<skill_template [^>]*skill_id="%s".*?</skill_template>'%i,t,re.S)
    print(m[0][:1500] if m else i+' none'); print()
