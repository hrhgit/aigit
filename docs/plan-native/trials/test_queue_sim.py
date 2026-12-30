# 用本机 aigit-test 的排队记录，按固定名额重放几种调度办法。说明见 ../test-scheduling.md
import os
import sqlite3,json,random
d=sqlite3.connect('file:'+os.path.expanduser('~/.local/state/aigit/test/jobs-history.db')+'?mode=ro',uri=True)
S=[json.loads(r[0]) for r in d.execute("select sample from samples order by id")]
S=[s for s in S if s['run_ms'] and s['started_at_ms']]
base=[(s['submitted_at_ms']/1000,s['run_ms']/1000,(s['estimated_ms'] or 0)/1000,s['agent'] or i) for i,s in enumerate(S)]
q=lambda a,p:sorted(a)[int((len(a)-1)*p)]
def sim(J,pol,k=2,short=60,cut=None,slow=1.0):
    # event simulation; k equal places; cut = longest unbroken piece; reserve: only short in last place
    ev=sorted(range(len(J)),key=lambda i:J[i][0]); t=0;i=0;Q=[];run=[];left=[j[1] for j in J];fin=[0]*len(J);done=[0]*len(J);busy=0
    while i<len(ev) or Q or run:
        nxt=[]
        if i<len(ev):nxt.append(J[ev[i]][0])
        if run:nxt.append(min(r[0] for r in run))
        t=max(t,min(nxt))
        while i<len(ev) and J[ev[i]][0]<=t+1e-9:Q.append(ev[i]);i+=1
        for r in [r for r in run if r[0]<=t+1e-9]:
            run.remove(r);left[r[1]]-=r[2];done[r[1]]+=r[2]
            if left[r[1]]>1e-6:Q.append(r[1])
            else:fin[r[1]]=t
        while len(run)<k and Q:
            est=lambda x:J[x][2] or 60
            key={'fifo':lambda x:J[x][0],'now':lambda x:J[x][0]+est(x),'sjf':lambda x:J[x][1],'las':lambda x:(done[x],J[x][0])}
            C=Q
            if pol=='reserve':
                nl=sum(1 for r in run if J[r[1]][1]>short)
                C=[x for x in Q if J[x][1]<=short or nl<k-1]
                if not C:break
                x=min(C,key=key['fifo'])
            else:x=min(C,key=key[pol])
            Q.remove(x);p=min(left[x],cut or 1e18);run.append((t+p,x,p))
    sl=[max(1,(fin[i]-J[i][0])/max(J[i][1],10)) for i in range(len(J))]
    ws=[fin[i]-J[i][0]-J[i][1] for i in range(len(J)) if J[i][1]<=short]; wl=[fin[i]-J[i][0]-J[i][1] for i in range(len(J)) if J[i][1]>600]
    return f"slowdown avg {sum(sl)/len(sl):6.1f} p95 {q(sl,.95):6.1f} | short wait p50 {q(ws,.5):5.0f} p95 {q(ws,.95):6.0f} max {max(ws):6.0f} | long wait p50 {q(wl,.5):5.0f} max {max(wl):6.0f} | end {max(fin)-J[0][0]:.0f}"
for load,name in((1,'as recorded'),(1.6,'1.6x busier')):
    t0=base[0][0];J=[((a-t0)/load,b,c,d) for a,b,c,d in base]
    print(name,len(J))
    for n,a in [('order of arrival',dict(pol='fifo')),('today\'s score',dict(pol='now')),('shortest first, perfect guess',dict(pol='sjf')),('one place kept for short',dict(pol='reserve')),('cut 60s, least-done first',dict(pol='las',cut=60)),('cut 300s, least-done first',dict(pol='las',cut=300))]:
        print(f'  {n:30s}',sim(J,**a))
