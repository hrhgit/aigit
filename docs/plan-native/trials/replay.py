"""回放真实的版本事件：同一文件被几方同时改时，保存那一刻合不合得上，比现在早多久发现。只读仓库。"""
# 用法：aigit events --json > ev.json; replay.py <仓库> ev.json
import json, os, subprocess as sp, sys, tempfile, statistics as st
from functools import lru_cache
repo, evfile = sys.argv[1], sys.argv[2]
ev = json.load(open(evfile))["events"]
def git(*a, ok=False):
    r = sp.run(["git", "-C", repo, *a], capture_output=True)
    if r.returncode and not ok: raise RuntimeError(r.stderr.decode())
    return r
@lru_cache(None)
def have(c): return git("cat-file", "-e", c + "^{commit}", ok=True).returncode == 0
@lru_cache(None)
def files(base, ver): return frozenset(git("diff-tree", "-r", "--name-only", "--no-renames", "-z", base, ver).stdout.decode().split("\0")[:-1])
@lru_cache(None)
def mbase(a, b): return a if a == b else git("merge-base", a, b).stdout.decode().strip()
cat = sp.Popen(["git", "-C", repo, "cat-file", "--batch"], stdin=sp.PIPE, stdout=sp.PIPE)
@lru_cache(None)
def blob(c, f):
    cat.stdin.write(f"{c}:{f}\n".encode()); cat.stdin.flush()
    h = cat.stdout.readline().split()
    if h[-1] == b"missing": return None
    n = int(h[2]); out = cat.stdout.read(n); cat.stdout.read(1); return out
tmp = tempfile.mkdtemp()
@lru_cache(None)
def merge(o, a, b):
    if a == b: return "一样"
    if a == o or b == o: return "只有一方改"
    if None in (o, a, b): return "撞上"
    ps = []
    for n, c in (("a", a), ("o", o), ("b", b)):
        p = os.path.join(tmp, n); open(p, "wb").write(c); ps.append(p)
    return "合得上" if sp.run(["git", "merge-file", "-p", "-q", *ps], capture_output=True).returncode == 0 else "撞上"
WINDOW = 1800
live, seen, info, gaps, pair, ends, found, nver = {}, {}, {}, [], {}, {}, [], 0
for e in ev:
    c, d, t = e["change"], e["data"], e["time"]
    if e["kind"] == "opened": info[c] = (d["who"]["machine"].split("-")[0], (d["who"]["agent"] or "?")[:12], d["title"][:26])
    if e["kind"] == "version":
        nver += 1
        if c in seen: gaps.append(t - seen[c])
        seen[c] = t; live[c] = (d["base"], d["version"]); mine = files(*live[c])
        for o, (b2, v2) in list(live.items()):
            if o == c or t - seen[o] > WINDOW: continue
            for f in mine & files(b2, v2):
                r = merge(blob(mbase(d["base"], b2), f), blob(d["version"], f), blob(v2, f))
                pair.setdefault(tuple(sorted((c, o))), {}).setdefault(f, []).append((t, r))
    elif e["kind"] in ("closed", "landed"): ends.setdefault(c, []).append(t); live.pop(c, None)
    elif e["kind"] == "conflict_found": found.append((t, c, d.get("with"), len(d["paths"])))
print(f"版本 {nver}，改动 {len(seen)} 个，同一改动相邻两版间隔：中位 {st.median(gaps):.0f} 秒")
tot = {"合得上": 0, "撞上": 0, "内容一样": 0}
for p, fs in sorted(pair.items(), key=lambda x: min(v[0][0] for v in x[1].values())):
    n = {"合得上": 0, "撞上": 0, "内容一样": 0}; t0 = None
    for f, v in fs.items():
        k = "撞上" if any(r == "撞上" for _, r in v) else "合得上" if any(r == "合得上" for _, r in v) else "内容一样"
        n[k] += 1; tot[k] += 1
        for t, r in v:
            if r == "撞上": t0 = min(t0 or t, t)
    cur = [t for t, a, b, _ in found if {a, b} == set(p)]
    fin = [t for c in p for t in ends.get(c, []) if t0 and t >= t0]
    print(p[0][:6], p[1][:6], n, "现行报", (cur[0] - t0 if cur and t0 else None), "落地在", (min(fin) - t0 if fin else None), info.get(p[0]), info.get(p[1]))
print("合计", tot, "几对改动", len(pair))
for x in found: print("事件", x[0], x[1][:6], (x[2] or "主干")[:6], x[3], "个文件")
