# 估算近 300 次落地各牵动多少条测试。在仓库根目录运行。说明见 ../test-scheduling-merge.md
import json,subprocess,collections,os,re,glob
r=os.getcwd();R=lambda *a:subprocess.run(a,cwd=r,capture_output=True,text=True).stdout
m=json.loads(R('cargo','metadata','--format-version','1','--no-deps','--offline'))
P={p['name']:os.path.relpath(os.path.dirname(p['manifest_path']),r) for p in m['packages']}
def owner(f): return max((n for n,d in P.items() if f.startswith(d+'/')),key=lambda n:len(P[n]),default=None)
# test entries: (pkg, target) -> count of tests; target files by dir/mod
cnt=collections.Counter();spawn=collections.defaultdict(set);ent=collections.defaultdict(set)
T={p['name']:{t['name']:os.path.relpath(t['src_path'],r) for t in p['targets'] if 'test' in t['kind']} for p in m['packages']}
bins={t['name']:p['name'] for p in m['packages'] for t in p['targets'] if 'bin' in t['kind']}
def entry(f):
    p=owner(f)
    if not p: return None
    rel=f[len(P[p])+1:]
    if rel.startswith('tests/'):
        for n,s in T[p].items():
            if s==f: return (p,n)
        # single `all` entry or shared module
        return (p,'all') if 'all' in T[p] else (p,'*tests')
    return (p,'*src')
for f in R('git','ls-files','*.rs').split():
    p=owner(f)
    if not p: continue
    try:t=open(f'{r}/{f}').read()
    except: continue
    k=len(re.findall(r'#\[(?:tokio::)?test',t))
    e=entry(f)
    if k: cnt[(p,'unit' if e[1]=='*src' else e[1])]+=k
    if '/tests/' in f or 'test' in f:
        for b,q in bins.items():
            if q!=p and re.search(r'"%s"'%re.escape(b),t): spawn[p].add(q)
rev=collections.defaultdict(set)
for p in m['packages']:
    for d in p['dependencies']:
        if d['name'] in P: rev[d['name']].add(p['name'])
rs=collections.defaultdict(set)
for p,qs in spawn.items():
    for q in qs: rs[q].add(p)
def clo(s,run):
    lib=set(s);t=list(s)
    while t:
        for y in rev[t.pop()]:
            if y not in lib: lib.add(y);t.append(y)
    if run:
        for x in list(lib): lib|=rs[x]
    return lib
pk=collections.Counter()
for (p,_),k in cnt.items(): pk[p]+=k
tot=sum(pk.values());print('tests',tot,'packages with tests',len(pk),'entries',len(cnt))
rows=[]
for c in R('git','log','--first-parent','--format=%H','-300','aigit/main').split():
    fs=[f for f in R('git','diff','--name-only',c+'^1',c).split() if not f.endswith('.md')]
    es={entry(f) for f in fs}-{None}
    own={p for p,_ in es}; src={p for p,e in es if e=='*src'}
    a=sum(pk[p] for p in own)
    full=sum(pk[p] for p in clo(src,True)|own); lib=sum(pk[p] for p in clo(src,False)|own)
    # entry level: test-only edits rerun just that entry; src edits rerun own package
    en=sum(pk[p] for p in src)+sum(cnt[e] if e in cnt else pk[e[0]] for e in es if e[0] not in src)
    rows.append((bool(own),bool(src),full/tot,lib/tot,a/tot,en/tot))
n=len(rows);q=lambda v,p:sorted(v)[int((len(v)-1)*p)]
print('landings',n,'touch no package',sum(not x[0] for x in rows),'only test files',sum(x[0] and not x[1] for x in rows))
for i,name in((2,'all affected incl. launched programs'),(3,'cargo dependents'),(4,'changed packages'),(5,'changed packages, test-only edits by entry')):
    v=[x[i] for x in rows];print(f'{name:45s} mean {sum(v)/n:.1%} median {q(v,.5):.1%} p75 {q(v,.75):.1%} p90 {q(v,.9):.1%}')
print('launched by tests of',{q:len(v) for q,v in sorted(rs.items(),key=lambda x:-len(x[1]))[:8]})
