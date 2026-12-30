"""Second, separate computation of formal/TestScheduleRun.lean. Same rules, written on its own.
usage: test_design_check.py trace.csv cores tenths"""
import csv, sys, math
path, C, U = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
J = [dict(a=int(r['arrive']), run=int(r['run']), est=int(r['est']), c=int(r['compile']), p=int(r['packages']), rep=r['repeat'] == '1') for r in csv.DictReader(open(path))]
qt = lambda v, p: sorted(v)[(len(v) - 1) * p // 100] if v else 0
mean = lambda v: (sum(v) + len(v) // 2) // len(v) if v else 0
typ = qt([j['est'] for j in J if j['est']], 50)

def go(J, slots=None, keep=0, pick=lambda j: j['a'], first=None, back=0, permits=None):
    n = len(J); work = [j['run'] * U for j in J]; got = [0] * n; end = [None] * n
    waiting = []; inside = []; i = t = 0
    while i < n or waiting or inside:
        if not waiting and not inside: t = max(t, J[i]['a'])
        while i < n and J[i]['a'] <= t: waiting.append(i); i += 1
        for x in sorted(waiting, key=lambda x: (pick(J[x]), x)) if slots else list(waiting):
            big = J[x]['run'] > 60
            if slots is None or (len(inside) < slots and (not big or sum(J[y]['run'] > 60 for y in inside) < slots - keep)):
                inside.append(x); waiting.remove(x)
        s = sorted(inside); k = t % len(s) if s else 0; line = s[k:] + s[:k]
        if first: line.sort(key=lambda x: first(got[x]))
        if permits is not None:
            free = permits; ok = []
            for x in line:
                if got[x] * 100 < work[x] * J[x]['c']:
                    if not free: continue
                    free -= 1
                ok.append(x)
            line = ok
        need = {x: min(U, work[x] - got[x]) for x in line}; cpu = C * 10; b = min(back, cpu)
        for x in reversed(line):
            g = min(b, need[x]); b -= g; cpu -= g; need[x] -= g; got[x] += g
        for x in line:
            g = min(cpu, need[x]); cpu -= g; got[x] += g
        t += 1
        for x in [x for x in inside if got[x] >= work[x]]: inside.remove(x); end[x] = t
    return end

def show(name, was, J, end):
    f = [e - j['a'] for e, j in zip(end, J)]; k = range(len(J))
    s = [f[i] - J[i]['run'] for i in k if was[i]['run'] <= 60]; l = [f[i] * 100 // was[i]['run'] for i in k if was[i]['run'] > 600]
    print(','.join(map(str, [name, (sum(f) + 30) // 60, mean(f), mean(s), qt(s, 95), qt(s, 100), mean(l), max(end), 'ok'])))

lev = lambda g: sum(g // U >= x for x in (20, 60, 300))
dbl = lambda g: (g // U // 10 + 1).bit_length() - 1
F = dict(first=lev, back=C); G = dict(first=dbl, back=C); H = dict(G, permits=C)
for name, kw in [("A places, today's order", dict(slots=2, pick=lambda j: j['a'] + (j['est'] or typ))),
                 ("B places, shortest first, perfect guess", dict(slots=2, pick=lambda j: j['run'])),
                 ("C three places, one kept for short", dict(slots=3, keep=1)), ("D no places, equal shares", {}),
                 ("E no places, least used first", dict(first=lambda g: g)), ("F no places, four levels, a tenth to the back", F),
                 ("G as F, a level for every doubling", G), ("H as G, one compile per core", H)]:
    show(name, J, J, go(J, **kw))
# least work left first, one job may use every core
n = len(J); rest = [j['run'] * U for j in J]; end = [0] * n; t = i = 0; act = []
while i < n or act:
    if not act: t = max(t, J[i]['a'])
    while i < n and J[i]['a'] <= t: act.append(i); i += 1
    cpu = C * 10; t += 1
    for x in sorted(act, key=lambda x: (rest[x], x)):
        g = min(cpu, rest[x]); cpu -= g; rest[x] -= g
        if not rest[x]: act.remove(x); end[x] = t
print('lower bound of the mean,%d' % max(mean([e - j['a'] for e, j in zip(end, J)]), mean([j['run'] for j in J])))
M = [j for j in J if not j['rep']]; show("I as H, repeats merged", M, M, go(M, **H))
K = [dict(j, run=math.ceil(j['run'] / j['p'])) for j in M]; show("J as I, one package each", M, K, go(K, **H))
