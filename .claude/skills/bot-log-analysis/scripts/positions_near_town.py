import botlog
LOG=botlog.take_log()
import re
b=[]
for l in botlog.lines(LOG):
    m=re.search(r'n=(\d+).*(?:from=(?:Position \{ x: |\[)|me=Position \{ x: )(\d+\.?\d*),(?: y:)? (\d+\.?\d*),(?: z:)? (\d+\.?\d*)',l)
    if m and 230<float(m[2])<420 and 2640<float(m[3])<2820: b.append((float(m[4]),m[1],l[11:19],re.sub(r'.*\}: ?','',l)[:60]))
from collections import Counter
print(len(b),'positions near the town; by height',sorted(Counter(int(z//20)*20 for z,*_ in b).items()))
for r in b[:12]: print(r)
