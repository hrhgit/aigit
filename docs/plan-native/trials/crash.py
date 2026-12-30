"""落地中途杀进程。甲：真实的 aigit。乙：状态只有一份的原型（SQLite），外加导出到 Git。看杀完有几处对不上，照常再跑一次能不能全部恢复。"""
# 用法：crash.py aigit|原型 <次数> <随机种子>。只在临时目录里建仓库
import collections, hashlib, os, random, shutil, signal, sqlite3, subprocess as sp, sys, tempfile, time
MODE, N, SEED = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]); FILES = 40
rnd = random.Random(SEED); root = os.path.realpath(tempfile.mkdtemp()); A, B = f"{root}/a", f"{root}/b"
env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "AIGIT_", "CLAUDE"))}
env |= dict(HOME=root, XDG_CONFIG_HOME=f"{root}/.config", GIT_CONFIG_GLOBAL=f"{root}/gc", GIT_CONFIG_NOSYSTEM="1", TRIAL=root)
def run(d, *a, ok=True, inp=None):
    r = sp.run(a, cwd=d, env=env, capture_output=True, text=True, input=inp)
    if ok and r.returncode: raise RuntimeError(f"{a}: {r.stdout}{r.stderr}")
    return r.stdout.strip()
def tree(d): return {f: open(f"{d}/{f}").read() for f in sorted(os.listdir(d)) if f.startswith("f")}
def edit(d, r):
    for i in range(FILES): open(f"{d}/f{i:02}", "w").write(f"{r} {i}\n" * 50)
def trial_pids():
    marker = f"TRIAL={root}".encode()
    if sys.platform == "darwin":
        # Detached runners escape the original process group. Check the exact
        # trial marker and skip zombies that are already waiting to be reaped.
        rows = sp.check_output(["ps", "-axww", "-E", "-o", "pid=,stat=,command="])
        for row in rows.splitlines():
            parts = row.split()
            if len(parts) >= 3 and not parts[1].startswith(b"Z") and marker in parts[2:]:
                yield int(parts[0])
    else:
        for x in os.listdir("/proc"):
            if x.isdigit():
                try:
                    with open(f"/proc/{x}/environ", "rb") as f:
                        if marker in f.read().split(b"\0"): yield int(x)
                except OSError: pass
def kill_all(p):
    try: os.killpg(p, signal.SIGKILL)
    except ProcessLookupError: pass
    except PermissionError:
        # macOS returns EPERM for a process group containing only a zombie.
        if sys.platform != "darwin": raise
        try: os.kill(p, signal.SIGKILL)
        except ProcessLookupError: pass
    for pid in trial_pids():
        try: os.kill(pid, signal.SIGKILL)
        except ProcessLookupError: pass
def idle():
    for _ in range(200):
        if not any(trial_pids()): return
        time.sleep(0.02)
    raise RuntimeError("试验进程仍在运行")
def put(p, t): open(p + ".tmp", "w").write(t); os.replace(p + ".tmp", p)
run(root, "git", "init", "-q", "-b", "main", A); run(A, "git", "config", "--global", "user.name", "t"); run(A, "git", "config", "--global", "user.email", "t@example.invalid")
edit(A, "init"); run(A, "git", "add", "-A"); run(A, "git", "commit", "-qm", "init")

if MODE == "aigit":
    print("试验程序", shutil.which("aigit"), "种子", SEED, flush=True)
    run(A, "aigit", "init"); run(A, "aigit", "connect", B); idle()
    gitdirs = {d: run(d, "git", "rev-parse", "--absolute-git-dir") for d in (A, B)}
    branches = {d: run(d, "git", "symbolic-ref", "HEAD") for d in (A, B)}
    lock_paths = {f"{gitdirs[A]}/packed-refs.lock"}
    for d in (A, B):
        lock_paths.update((f"{gitdirs[d]}/HEAD.lock", f"{gitdirs[d]}/index.lock",
                           f"{gitdirs[A]}/{branches[d]}.lock"))
    ref_lock_paths = {p for p in lock_paths if not p.endswith("/index.lock")}
    def private_scratch():
        paths = []
        for gd in gitdirs.values():
            with os.scandir(gd) as entries:
                paths.extend(e.path for e in entries if e.name.startswith(("aigit-index.tmp.", "aigit-index.edit."))
                             and e.is_file(follow_symlinks=False))
        return paths
    def cmd(): return ["aigit", "land", "-m", "x"]
    def places():
        t = run(A, "git", "rev-parse", "refs/aigit/main")
        def q(d, *args):
            res = sp.run(["git", *args], cwd=d, env=env, capture_output=True, text=True)
            return res.stdout.strip() if res.returncode == 0 else None
        return {"main 分支": q(A, "rev-parse", "main") == t, "主检出的文件或索引": q(A, "--no-optional-locks", "status", "--porcelain") == "" and q(A, "rev-parse", "HEAD") == t,
                "干活目录的分支或索引": q(B, "--no-optional-locks", "status", "--porcelain") == "" and q(B, "rev-parse", "HEAD^{tree}") == q(B, "rev-parse", t + "^{tree}")}
    def repair():
        for d in (B, A): run(d, "aigit", "sync", ok=False)
        run(B, "aigit", "land", "-m", "x", ok=False); idle(); run(A, "aigit", "sync", ok=False); idle()
    def trunk(): return {l.split("\t")[1]: 0 for l in run(A, "git", "ls-tree", "refs/aigit/main").split("\n")}, run(A, "git", "show", "refs/aigit/main:f39")
else:
    shutil.copytree(A, B, ignore=shutil.ignore_patterns(".git")); D = f"{root}/s.db"
    def db():
        c = sqlite3.connect(D, timeout=30, isolation_level=None); c.execute("pragma journal_mode=wal"); c.execute("pragma synchronous=normal"); return c
    c = db(); c.executescript("create table blob(h primary key,t); create table ver(n integer primary key,files); create table dir(p primary key,n);")
    import json
    def save(c, files):
        for t in files.values(): c.execute("insert or ignore into blob values(?,?)", (H(t), t))
        c.execute("insert into ver(files) values(?)", (json.dumps({f: H(t) for f, t in files.items()}),))
    H = lambda t: hashlib.sha256(t.encode()).hexdigest()
    def ver(c, n): return json.loads(c.execute("select files from ver where n=?", (n,)).fetchone()[0])
    def top(c): return c.execute("select max(n) from ver").fetchone()[0]
    c.execute("begin"); save(c, tree(A)); [c.execute("insert into dir values(?,1)", (d,)) for d in (A, B)]; c.execute("commit")
    def bring(c, d):  # 唯一的一条规则：现状等于目标就跳过，等于旧版就写，都不等就是用户改的，不动
        n = top(c); old, new = ver(c, c.execute("select n from dir where p=?", (d,)).fetchone()[0]), ver(c, n); now = tree(d); keep = False
        for f, h in new.items():
            x = H(now[f]) if f in now else None
            if x == h: continue
            if x == old.get(f): put(f"{d}/{f}", c.execute("select t from blob where h=?", (h,)).fetchone()[0])
            else: keep = True
        if not keep: c.execute("update dir set n=? where p=?", (n, d))
    def export(c):  # Git 只是导出：导到哪一版，从 Git 自己的提交说明里读
        last = int(run(A, "git", "log", "-1", "--format=%B", "refs/heads/out", ok=False).split(" ")[-1] or 0) if run(A, "git", "for-each-ref", "refs/heads/out") else 0
        for n in range(last + 1, top(c) + 1):
            fs = ver(c, n); hs = [run(A, "git", "hash-object", "-w", "--stdin", inp=c.execute("select t from blob where h=?", (h,)).fetchone()[0]) for h in fs.values()] if n == top(c) else None
            if hs is None: continue
            t = run(A, "git", "mktree", inp="".join(f"100644 blob {h}\t{f}\n" for f, h in zip(fs, hs)))
            p = ["-p", "refs/heads/out"] if last else []; run(A, "git", "update-ref", "refs/heads/out", run(A, "git", "commit-tree", t, *p, "-m", f"版本 {n}")); last = n
    def land():
        c = db(); cur = tree(B); n = top(c)
        if {f: H(t) for f, t in cur.items()} != ver(c, n):
            c.execute("begin immediate"); save(c, cur); c.execute("commit")
        for d in (B, A): bring(c, d)
        export(c)
    def places():
        c = db(); v = ver(c, top(c)); eq = lambda d: {f: H(t) for f, t in tree(d).items()} == v
        return {"主检出的文件": eq(A), "干活目录登记的版本": c.execute("select n from dir where p=?", (B,)).fetchone()[0] == top(c), "导出的 Git 分支": run(A, "git", "log", "-1", "--format=%B", "refs/heads/out", ok=False) == f"版本 {top(c)}"}
    repair = land; land()
    def trunk(): c = db(); v = ver(c, top(c)); return v, c.execute("select t from blob where h=?", (v["f39"],)).fetchone()[0].strip()

def start():
    if MODE == "aigit":
        return sp.Popen(cmd(), cwd=B, env=env, stdout=sp.DEVNULL, stderr=sp.DEVNULL, start_new_session=True)
    p = os.fork()
    if p == 0: os.setsid(); land(); os._exit(0)
    return p
def wait(proc):
    if MODE == "aigit": return proc.wait()
    return os.waitstatus_to_exitcode(os.waitpid(proc, 0)[1])
ds = []
for i in range(4):
    edit(B, f"warm{i}"); t = time.time(); p = start(); wait(p); idle(); ds.append(time.time() - t)
T = sorted(ds)[1]; seen = collections.Counter(); bad = 0; behind = collections.Counter(); done = killed = 0; miss = collections.Counter(); extra = collections.Counter(); stale = collections.Counter()
locks_seen = collections.Counter(); ref_lock_rounds = 0; moved_lock_rounds = 0; private_rounds = 0
for i in range(N):
    edit(B, f"{MODE}{i}"); p = start(); time.sleep(rnd.uniform(0, T)); kill_all(p.pid if MODE == "aigit" else p)
    if wait(p) == -signal.SIGKILL: killed += 1
    idle()
    if MODE == "aigit":
        locks = {p for p in lock_paths if os.path.isfile(p)}
        private_rounds += bool(private_scratch())
        if locks & ref_lock_paths: ref_lock_rounds += 1
        if locks:
            found = {os.path.relpath(p, root): os.stat(p).st_size for p in sorted(locks)}
            locks_seen.update(found.keys())
            print(f"第 {i+1} 次留下 Git 锁", found, flush=True)
    off = [k for k, v in places().items() if not v]; landed = trunk()[1].startswith(f"{MODE}{i} "); done += 1
    seen[("已进主干" if landed else "没进主干", "、".join(off) or "都一致")] += 1; behind[len(off)] += 1
    repair(); pl = places()
    expected = {f"f{j:02}": f"{MODE}{i} {j}\n" * 50 for j in range(FILES)}
    good = all(pl.values()) and trunk()[1].startswith(f"{MODE}{i} ") and tree(A) == tree(B) == expected
    if (i + 1) % 25 == 0: print(f"已做 {i+1} 次，前台被杀 {killed} 次，未恢复 {bad}", flush=True)
    if not good:
        print(f"第 {i+1} 次，现场 {root}，再跑后 {pl}", flush=True)
        r = sp.run(["aigit", "sync"], cwd=B, env=env, capture_output=True, text=True) if MODE == "aigit" else None
        why = "aigit 说判断不了，要手工 --recover" if r and "--recover" in r.stderr else "其他：" + str([k for k, v in pl.items() if not v])
        same = MODE == "aigit" and tree(A) == tree(B) and run(B, "git", "write-tree") == run(B, "git", "rev-parse", "refs/aigit/main^{tree}")
        miss[why + ("；其实文件和暂存区都已是新版本" if same else "")] += 1; bad += 1
        if MODE == "aigit" and any(os.path.isfile(p) for p in locks & ref_lock_paths):
            idle()
            saved = f"{root}/captured-locks/{i+1}"
            for p in locks:
                if os.path.isfile(p):
                    dst = os.path.join(saved, os.path.relpath(p, root))
                    os.makedirs(os.path.dirname(dst), exist_ok=True)
                    os.rename(p, dst)
            moved_lock_rounds += 1
            repair()
            pl = places()
            if all(pl.values()) and trunk()[1].startswith(f"{MODE}{i} ") and tree(A) == tree(B) == expected:
                print("挪走锁后核对通过，原锁保存在", saved, flush=True)
                continue
            print("挪走锁仍未恢复，保留现场", root, flush=True)
            break
        if r and "--recover" in r.stderr:
            import re
            t = sp.run(["aigit", "sync", "--recover"], cwd=B, env=env, capture_output=True, text=True); m = re.search(r"--recover ([0-9a-f]{8,})", t.stdout + t.stderr)
            if not m: print("没找到确认码", (t.stdout + t.stderr)[:900]); break
            run(B, "aigit", "sync", "--recover", m[1], ok=False)
        n = 0
        while not all(places().values()) and n < 5: time.sleep(.3); repair(); n += 1
        extra[n] += 1; pl = places()
        if not all(pl.values()):  # 看剩下的那个文件是不是写了一半
            kinds = []
            for d in (A, B):
                for l in sp.run(["git", "status", "--porcelain"], cwd=d, env=env, capture_output=True, text=True).stdout.splitlines():
                    f = l[3:]; now = open(f"{d}/{f}").read() if os.path.exists(f"{d}/{f}") else None; whole = run(d, "git", "show", f"refs/aigit/main:{f}")
                    kinds.append("文件不见了" if now is None else "空文件" if now == "" else "只写了一半" if whole.startswith(now.strip()) and len(now.strip()) < len(whole) else "内容完整")
            for d in (A, B): run(d, "git", "checkout", "HEAD", "--", ".", ok=False)
            repair(); repair(); ok = all(places().values()); stale["剩下的文件：" + "、".join(kinds) + ("；还原它就好" if ok else "；还原也不行")] += 1
            if not ok: break

print(f"{MODE}：落地一次约 {T*1000:.0f} 毫秒，随机杀 {done} 次（前台被杀 {killed} 次），照常再跑一次后仍没恢复 {bad}", dict(miss), "又跑几遍", dict(extra), dict(stale))
if MODE == "aigit":
    print(f"留下引用锁 {ref_lock_rounds} 轮，手动挪走 {moved_lock_rounds} 轮，各路径计数", dict(locks_seen))
    print(f"观察到私有临时索引 {private_rounds} 轮，最后剩 {len(private_scratch())} 个文件")
for k, v in seen.most_common(): print("  ", v, *k)
if not bad: shutil.rmtree(root, ignore_errors=True)
else: sys.exit(1)
