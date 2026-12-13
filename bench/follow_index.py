#!/usr/bin/env python3
"""In-memory SQLite benchmark & regression checks for F2 follow_dir scheduling."""

import sqlite3

COUNTS, BATCH, ROUND = (100, 10000), 8, 100

SCHEMA = """
CREATE TABLE follow_target(
    id INTEGER PRIMARY KEY CHECK (id = 1),
    epoch INTEGER NOT NULL, round INTEGER NOT NULL, main TEXT NOT NULL, config INTEGER NOT NULL
);
CREATE TABLE follow_dir(
    dir_id TEXT PRIMARY KEY, gitdir TEXT NOT NULL, checked INTEGER NOT NULL,
    poke TEXT, reason TEXT, dependency TEXT, wait_id TEXT
);
CREATE INDEX idx_follow_dir_poke ON follow_dir(checked, dir_id, poke) WHERE poke IS NOT NULL;
CREATE INDEX idx_follow_dir_checked_unpoked ON follow_dir(checked, dir_id, poke) WHERE poke IS NULL;
"""

SQL_OR = (
    "SELECT dir_id FROM follow_dir WHERE poke IS NOT NULL OR checked < :round "
    "ORDER BY CASE WHEN poke IS NULL THEN 1 ELSE 0 END, checked, dir_id LIMIT :batch"
)
SQL_POKE = "SELECT dir_id FROM follow_dir WHERE poke IS NOT NULL ORDER BY checked, dir_id LIMIT :batch"
SQL_CHECKED = (
    "SELECT dir_id FROM follow_dir WHERE poke IS NULL AND checked < :round "
    "ORDER BY checked, dir_id LIMIT :batch"
)
SQL_CAS_SETTLE = """
UPDATE follow_dir SET checked = :plan_round, poke = NULL
WHERE dir_id = :dir_id AND checked = :old_checked AND poke IS :old_poke
  AND EXISTS (SELECT 1 FROM follow_target WHERE id = 1 AND epoch = :plan_epoch AND round = :plan_round)
"""


def make_db(rows, target_round=ROUND, epoch=1):
    con = sqlite3.connect(":memory:")
    con.executescript(SCHEMA)
    con.execute("INSERT INTO follow_target VALUES (1, ?, ?, ?, 1)", (epoch, target_round, "a" * 40))
    con.executemany("INSERT INTO follow_dir VALUES (?, ?, ?, ?, NULL, NULL, NULL)", rows)
    return con


def build_rows(n, mode):
    if mode == "idle":
        return [(f"d-{i:06d}", f"/w/{i}", ROUND, None) for i in range(n)]
    if mode == "sparse":
        stale, poked = {(n * 3) // 10, (n * 7) // 10}, {(n * 5) // 10, (n * 9) // 10}
        return [
            (f"d-{i:06d}", f"/w/{i}", ROUND - (1 if i == n - 1 else 2 if i in stale else 0),
             f"p-{i:06d}" if (i == n - 1 or i in poked) else None)
            for i in range(n)
        ]
    # dense: 40% stale-only, 40% poked-only, 10% both, 10% up-to-date
    return [
        (f"d-{i:06d}", f"/w/{i}", ROUND - 1 - (i % 5) if (i % 10 < 4 or i % 10 == 8) else ROUND,
         f"p-{i:06d}" if 4 <= i % 10 <= 8 else None)
        for i in range(n)
    ]


def interleave_dedup(a, b, limit=BATCH):
    out, seen, iters, alive, turn = [], set(), [iter(a), iter(b)], [True, True], 0
    while len(out) < limit and any(alive):
        picked = next((x for x in iters[turn] if x not in seen), None)
        if picked is None:
            alive[turn] = False
        else:
            seen.add(picked)
            out.append(picked)
        turn ^= 1
    return out


def fetch_split(con, target_round=ROUND, limit=BATCH):
    p = [r[0] for r in con.execute(SQL_POKE, {"batch": limit}).fetchall()]
    c = [r[0] for r in con.execute(SQL_CHECKED, {"round": target_round, "batch": limit}).fetchall()]
    return interleave_dedup(p, c, limit)


def vm_steps(con, sql, params):
    con.execute(sql, params).fetchall()  # warm statement cache
    runs = []
    for _ in range(2):
        n = [0]
        con.set_progress_handler(lambda: (n.__setitem__(0, n[0] + 1), 0)[1], 1)
        try:
            con.execute(sql, params).fetchall()
        finally:
            con.set_progress_handler(None, 0)
        runs.append(n[0])
    assert runs[0] == runs[1], f"non-deterministic steps: {runs}"
    return runs[0]


def plan_of(con, sql, params):
    return " ; ".join(r[3] for r in con.execute("EXPLAIN QUERY PLAN " + sql, params).fetchall())


def verify_fairness_and_disjoint():
    # Overlap starvation: 20 both (checked=1) + 20 stale-only (checked=2).
    # Without `poke IS NULL`, checked query returns the same 8 overlapped rows -> 0 stale-only.
    con = make_db([(f"b-{i:02d}", f"/w/b{i}", 1, f"p-{i}") for i in range(20)] +
                  [(f"s-{i:02d}", f"/w/s{i}", 2, None) for i in range(20)])
    naive_ck = [r[0] for r in con.execute(
        "SELECT dir_id FROM follow_dir WHERE checked < :r ORDER BY checked, dir_id LIMIT :b",
        {"r": ROUND, "b": BATCH}).fetchall()]
    naive_pk = [r[0] for r in con.execute(SQL_POKE, {"batch": BATCH}).fetchall()]
    assert all(d.startswith("b-") for d in interleave_dedup(naive_pk, naive_ck))
    disjoint = fetch_split(con)
    assert len(disjoint) == len(set(disjoint)) == BATCH
    assert sum(d.startswith("b-") for d in disjoint) == 4 and sum(d.startswith("s-") for d in disjoint) == 4
    # Poke flood (OR starves stale-only), stale backfill, idle empty, defensive dedup.
    con2 = make_db([(f"p-{i:02d}", f"/w/p{i}", ROUND, f"t-{i}") for i in range(20)] +
                   [(f"s-{i:02d}", f"/w/s{i}", ROUND - 1, None) for i in range(20)])
    or_res = [r[0] for r in con2.execute(SQL_OR, {"round": ROUND, "batch": BATCH}).fetchall()]
    sp_res = fetch_split(con2)
    assert all(d.startswith("p-") for d in or_res)
    assert sum(d.startswith("p-") for d in sp_res) == 4 and sum(d.startswith("s-") for d in sp_res) == 4
    assert len(fetch_split(make_db([(f"s-{i:02d}", f"/w/s{i}", ROUND - 1, None) for i in range(12)]))) == BATCH
    assert fetch_split(make_db([(f"i-{i:02d}", f"/w/i{i}", ROUND, None) for i in range(10)])) == []
    assert interleave_dedup(["x", "a", "b"], ["x", "c", "a"], 4) == ["x", "c", "a", "b"]


def verify_cas_settlement():
    con = make_db([("d-null", "/w/1", ROUND - 1, None), ("d-poke", "/w/2", ROUND, "p-1"),
                   ("d-oldr", "/w/3", ROUND - 1, "p-r"), ("d-olde", "/w/4", ROUND - 1, "p-e")])
    settle = lambda d, ck, pk, pr=ROUND, pe=1: con.execute(SQL_CAS_SETTLE, {
        "dir_id": d, "old_checked": ck, "old_poke": pk, "plan_round": pr, "plan_epoch": pe,
    }).rowcount
    state = lambda d: con.execute("SELECT checked, poke FROM follow_dir WHERE dir_id=?", (d,)).fetchone()

    # New poke arriving (NULL -> p-new, p-1 -> p-2) blocks old settle and stays queued.
    con.execute("UPDATE follow_dir SET poke = 'p-new' WHERE dir_id = 'd-null'")
    assert settle("d-null", ROUND - 1, None) == 0 and state("d-null") == (ROUND - 1, "p-new")
    con.execute("UPDATE follow_dir SET poke = 'p-2' WHERE dir_id = 'd-poke'")
    assert settle("d-poke", ROUND, "p-1") == 0 and "d-poke" in fetch_split(con)
    assert settle("d-poke", ROUND, "p-2") == 1 and state("d-poke") == (ROUND, None)
    assert "d-poke" not in fetch_split(con)
    # Wrong checked / unknown dir_id fail.
    assert settle("d-oldr", ROUND - 2, "p-r") == 0 and settle("d-missing", ROUND - 1, "p-r") == 0
    # Old round must not settle once target advances; fresh plan_round confirms exactly plan_round.
    con.execute("UPDATE follow_target SET round = ? WHERE id = 1", (ROUND + 1,))
    assert settle("d-oldr", ROUND - 1, "p-r", pr=ROUND) == 0 and state("d-oldr") == (ROUND - 1, "p-r")
    assert settle("d-oldr", ROUND - 1, "p-r", pr=ROUND + 1) == 1 and state("d-oldr") == (ROUND + 1, None)
    # Old epoch must not settle after rebuild.
    con.execute("UPDATE follow_target SET epoch = 2 WHERE id = 1")
    assert settle("d-olde", ROUND - 1, "p-e", pr=ROUND + 1, pe=1) == 0 and state("d-olde") == (ROUND - 1, "p-e")


def main():
    print(f"SQLite {sqlite3.sqlite_version} | batch={BATCH} round={ROUND}")
    print(f"{'dirs':>6} {'mode':<7} | {'OR steps':>9} | {'Split (chk+pk)':>15} | {'ratio':>7}\n" + "-" * 50)
    plans = set()
    for n in COUNTS:
        for mode in ("idle", "sparse", "dense"):
            con = make_db(build_rows(n, mode))
            p_or, p_pk, p_ck = {"round": ROUND, "batch": BATCH}, {"batch": BATCH}, {"round": ROUND, "batch": BATCH}
            s_or, s_ck, s_pk = vm_steps(con, SQL_OR, p_or), vm_steps(con, SQL_CHECKED, p_ck), vm_steps(con, SQL_POKE, p_pk)
            plans.add((plan_of(con, SQL_OR, p_or), plan_of(con, SQL_CHECKED, p_ck), plan_of(con, SQL_POKE, p_pk)))
            tot = s_ck + s_pk
            print(f"{n:>6} {mode:<7} | {s_or:>9} | {f'{tot}({s_ck}+{s_pk})':>15} | {s_or / tot:>6.1f}x")
    assert len(plans) == 1, f"query plan varied: {plans}"
    p_or, p_ck, p_pk = next(iter(plans))
    print(f"\nEXPLAIN QUERY PLAN (identical across all cases):\n  OR:      {p_or}\n  Checked: {p_ck}\n  Poke:    {p_pk}")
    verify_fairness_and_disjoint()
    verify_cas_settlement()
    print("\n[PASS] disjoint partial-index fairness, dedup/backfill, and (epoch, round, dir_id, checked, poke) CAS.")


if __name__ == "__main__":
    main()
