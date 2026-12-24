import botlog
LOG=botlog.take_log()
import re,sys
n,a,b=sys.argv[1],float(sys.argv[2]),float(sys.argv[3])
def sec(x): h,m,s=x.split(':'); return int(h)*3600+int(m)*60+float(s)
for l in botlog.lines(LOG):
    m=re.match(r'\S+T(\S+?)Z\s+\w+\s+bot\{n=(\d+)[^}]*\}:?\s*(.*)',l)
    if m and m[2]==n and a<=sec(m[1])<=b: print(m[1][3:12],m[3][:170])
