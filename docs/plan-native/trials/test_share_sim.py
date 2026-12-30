# 不设名额、按已用 CPU 从少到多分 CPU 的重放。说明见 ../test-scheduling.md
# 2 cores shared; each job uses at most d cores. Compare fixed places with "start everything, least-done gets CPU first".
import sqlite3,json,random,os
d=sqlite3.connect('file:'+os.path.expanduser('~/.local/state/aigit/test/jobs-history.db')+'?mode=ro',uri=True)
S=[s for s in (json.loads(r[0]) for r in d.execute("select sample from samples order by id")) if s['run_ms'] and s['started_at_ms']][:115]
q=lambda a,p:sorted(a)[int((len(a)-1)*p)]
C=2.0
def sim(J,places=None,live=None,prio=True,q0=20,keep=0):
    res=[]
    # places: number allowed in, held until finish. live: in-memory cap; the rest wait outside, least-done first.
    n=len(J);o=sorted(range(n),key=lambda i:J[i][0]);t=J[o[0]][0];i=0;act=[];left=[j[1] for j in J];done=[0.]*n;fin=[0]*n;peak=0
    while i<n or act:
        while i<n and J[o[i]][0]<=t+1e-9:act.append(o[i]);i+=1
        if not act:t=J[o[i]][0];continue
        # bucket by attained service, doubling, then arrival
        b=lambda x:(0 if done[x]<q0 else 1 if done[x]<60 else 2 if done[x]<300 else 3)
        
        if live:
            for x in sorted((x for x in act if x not in res),key=lambda x:J[x][0]):
                old=sum(1 for y in res if done[y]>=60)
                if len(res)<live-(keep if old>=live-keep else 0) or (len(res)<live and old<=live-keep): res.append(x)
        inn=act[:places] if places else (res if live else act)
        peak=max(peak,len(inn));rate={};cap=C
        groups=sorted({b(x) for x in inn}) if prio else [None]
        for g in groups:
            m=[x for x in inn if g is None or b(x)==g]
            for k,x in enumerate(sorted(m,key=lambda x:J[x][2])):
                r=min(J[x][2],cap/(len(m)-k));rate[x]=r;cap-=r
        dt=5.
        if i<n:dt=min(dt,J[o[i]][0]-t)
        for x,r in rate.items():
            if r>1e-9:dt=min(dt,left[x]/r)
        dt=max(dt,1e-6);t+=dt
        for x,r in rate.items():left[x]-=r*dt;done[x]+=r*dt
        for x in [x for x in inn if left[x]<=1e-6]:act.remove(x);fin[x]=t;(x in res and res.remove(x))
    al=[j[1]/j[2] for j in J];sl=[max(1,(fin[k]-J[k][0])/max(al[k],10)) for k in range(n)]
    w=[fin[k]-J[k][0]-al[k] for k in range(n) if al[k]<=60];L=[(fin[k]-J[k][0])/al[k] for k in range(n) if al[k]>600]
    return sum(sl)/n,q(sl,.95),q(w,.95),max(w),sum(L)/len(L),peak
t0=S[0]['submitted_at_ms']
for load in(1,1.6):
    print('load',load)
    for name,a in [('2 places',dict(places=2,prio=False)),('no limit, least-done first',dict()),('3 stay in memory',dict(live=3)),('4 stay in memory',dict(live=4)),('6 stay in memory',dict(live=6)),('8 stay in memory',dict(live=8))]:
        R=[]
        for seed in range(5):
            random.seed(seed);J=[]
            for s in S:
                c=random.choice((.5,1,2));J.append(((s['submitted_at_ms']-t0)/1000/load,s['run_ms']/1000*c,c))
            R.append(sim(J,**a))
        print(f'  {name:40s} slowdown avg %5.1f p95 %6.1f | short wait p95 %5.0f max %5.0f | long slowdown %5.2f | most at once %.0f'%tuple(sum(r[k] for r in R)/len(R) for k in range(6)))
