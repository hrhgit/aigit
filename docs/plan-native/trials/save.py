"""几个写入者同时改一个真实文件：整份覆盖、按片段替换、保存时核对，各丢多少、多花多少时间。"""
# 用法：save.py <一个真实的源文件>
import hashlib, multiprocessing as mp, os, random, sqlite3, statistics as st, subprocess as sp, sys, tempfile, time
SRC = open(sys.argv[1]).read(); WRITERS, ROUNDS = 6, 25
def put(path, text):
    tmp = f"{path}.{os.getpid()}"; open(tmp, "w").write(text); os.replace(tmp, path)
def merge(o, a, b):
    with tempfile.TemporaryDirectory() as d:
        ps = []
        for n, t in zip("aob", (a, o, b)): ps.append(f"{d}/{n}"); open(ps[-1], "w").write(t)
        r = sp.run(["git", "merge-file", "-p", "-q", *ps], capture_output=True, text=True)
        return r.stdout if r.returncode == 0 else None
def db(root):
    c = sqlite3.connect(f"{root}/s.db", timeout=30, isolation_level=None); c.execute("pragma journal_mode=wal"); c.execute("pragma synchronous=normal"); return c
def edit(text, me, r, rnd, near):
    ls = text.split("\n"); i = rnd.choice([i for i, l in enumerate(ls[:40] if near else ls) if len(l) > 8 and ls.count(l) == 1])
    tag = f"// 改动 {me}-{r}"; old = ls[i]; ls[i] = old + tag; return "\n".join(ls), old, tag
def work(root, mode, me, near, q):
    rnd = random.Random(me * 7919 + near); path = f"{root}/f"; c = db(root) if mode.startswith("核对") else None
    took, retry, ok, clash = [], 0, [], 0
    for r in range(ROUNDS):
        base = open(path).read(); new, old, tag = edit(base, me, r, rnd, near)
        time.sleep(rnd.uniform(0.005, 0.04))  # 读完到写回之间的思考
        t = time.perf_counter()
        if mode == "覆盖" or mode == "核对，但一方是直接写文件的脚本" and me == 0: put(path, new); done = True
        elif mode == "片段":  # 照编辑工具：在现在的文件里找到原文，换掉再写
            now = open(path).read(); done = now.count(old) == 1 and bool(old.strip())
            if done: put(path, now.replace(old, old + tag))
        else:
            done = False; c.execute("begin immediate")  # 只在核对和写入这一小段互相等
            now = open(path).read(); out = new if now == base else merge(base, now, new); retry += now != base
            if out is None: c.execute("rollback")
            else:
                h = hashlib.sha256(out.encode()).hexdigest()
                c.execute("insert or ignore into blob values(?,?)", (h, out)); c.execute("insert into ver(who,blob) values(?,?)", (me, h))
                put(path, out); c.execute("commit"); done = True
        took.append(time.perf_counter() - t)
        if done: ok.append(tag)
        else: clash += 1
    q.put((took, retry, ok, clash))
for near in (0, 1):
    print("改动散在全文" if not near else "都挤在前 40 行", f"（{len(SRC.splitlines())} 行，{WRITERS} 方各改 {ROUNDS} 次）")
    for mode in ("覆盖", "片段", "核对", "核对，但一方是直接写文件的脚本"):
        with tempfile.TemporaryDirectory() as root:
            put(f"{root}/f", SRC); c = db(root); c.execute("create table blob(h primary key,t)"); c.execute("create table ver(n integer primary key,who,blob)")
            q = mp.Queue(); ps = [mp.Process(target=work, args=(root, mode, i, near, q)) for i in range(WRITERS)]
            [p.start() for p in ps]; got = [q.get() for _ in ps]; [p.join() for p in ps]
            final = open(f"{root}/f").read(); lines = set(); ok = [t for g in got for t in g[2]]
            lost = sum(1 for t in ok if not any(l.endswith(t) or t + "//" in l for l in final.split("\n")))
            took = sorted(x for g in got for x in g[0])
            print(f"  {mode}：报成功 {len(ok)}，其中丢了 {lost}；当场说明没写成 {sum(g[3] for g in got)}；需要合并 {sum(g[1] for g in got)}；保存用时中位 {st.median(took)*1000:.1f} 毫秒，最慢 5% {took[int(len(took)*.95)]*1000:.1f}")
