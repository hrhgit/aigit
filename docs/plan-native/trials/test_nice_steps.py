# 按 nice 的权重分 CPU，比较每档降多少、最低到哪。在仓库根目录运行。说明见 ../test-scheduling.md
import csv,sys,math
J=[dict(a=int(r['arrive']),run=int(r['run'])) for r in csv.DictReader(open('docs/plan-native/trials/test-queue-linux.csv'))]
W=[1024/1.25**n for n in range(20)]
q=lambda v,p:sorted(v)[(len(v)-1)*p//100]
def go(U,nice,wall,C=2.0):
    n=len(J);left=[j['run']*U for j in J];got=[0.]*n;end=[0]*n;i=t=0;act=[]
    while i<n or act:
        if not act:t=max(t,J[i]['a'])
        while i<n and J[i]['a']<=t:act.append(i);i+=1
        w={x:W[nice((t-J[x]['a']) if wall else got[x]/U)] for x in act};todo=list(act);cpu=C;g={}
        while todo:   # weighted share, nobody above U cores
            s=sum(w[x] for x in todo);full=[x for x in todo if cpu*w[x]/s>=U]
            if not full:
                for x in todo:g[x]=cpu*w[x]/s
                break
            for x in full:g[x]=U;cpu-=U;todo.remove(x)
        t+=1
        for x in list(act):
            got[x]+=g[x];left[x]-=g[x]
            if left[x]<=1e-9:act.remove(x);end[x]=t
    f=[e-j['a'] for e,j in zip(end,J)];s=[a-j['run'] for a,j in zip(f,J) if j['run']<=60];l=[a/j['run'] for a,j in zip(f,J) if j['run']>600]
    return f"{sum(f)/60:6.0f} {q(s,95):4.0f} {max(s):4.0f} {sum(l)/len(l):5.2f}"
lev=lambda s:int(math.log2(s/10+1))
print('step cap basis | total min, short p95, short max, long slowdown  for 1 core | 1.5 cores')
print('none          |',go(1,lambda s:0,0),'|',go(1.5,lambda s:0,0))
for step in(1,2,3,4,5):
    for cap in(10,15,19):
        for wall in(0,1):
            f=lambda s:min(cap,step*lev(s))
            print(step,cap,'wall' if wall else 'cpu ','     |',go(1,f,wall),'|',go(1.5,f,wall))
