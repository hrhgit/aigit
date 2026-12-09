//! The remembered merges stay within bounds (M2, docs/core/storage.md):
//! trimmed after a conflict refresh in a short write of its own, expired
//! rows first, then the least recently used over the cap, a step at a time;
//! a merge that is used again is kept.
mod common;
mod merging;

use common::{LINES, Lab};
use merging::{make_commit, publish_raw};
use std::time::{SystemTime, UNIX_EPOCH};

const C1: &str = "11111111111111111111111111111111";
const C3: &str = "33333333333333333333333333333333";
const CAP: i64 = 50_000;
const STEP: i64 = 2_000;

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

// M2：重算之后裁剪缓存：过期的先删，超出 5 万条时按最近用过的时间删最旧的，
// 一次最多 2000 条；重算时又用到的合并刷新了时间，不被删。
#[test]
fn trimmed_after_refresh_keeping_what_was_used() {
    let mut lab = Lab::new("merge-cache-trim");
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    lab.no_follow();
    let repo = lab.repo();
    let m0 = lab.git(&repo, &["rev-parse", "HEAD"]);
    let edit = |line: &str, to: &str| LINES.replacen(line, to, 1);
    let m1 = make_commit(
        &lab,
        &repo,
        &m0,
        C3,
        &[("f.txt", Some(&edit("1\n", "one\n")))],
    );
    lab.git(&repo, &["update-ref", "refs/aigit/main", &m1]);
    lab.quiet(&repo, &["ls"]);
    // Both edit f.txt: the change is merged onto main, and that is remembered.
    let v = make_commit(
        &lab,
        &repo,
        &m0,
        C1,
        &[("f.txt", Some(&edit("10\n", "ten\n")))],
    );
    publish_raw(&lab, C1, &v);

    let mut db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let real: i64 = db
        .query_row("SELECT COUNT(*) FROM merges", [], |r| r.get(0))
        .unwrap();
    assert!(real >= 1, "the merge onto main is remembered");
    let t = now();
    // The real ones were last used two hours ago: the oldest of all.
    db.execute("UPDATE merges SET time=?1", [t - 7200]).unwrap();
    let rules: String = db
        .query_row("SELECT rules FROM merges LIMIT 1", [], |r| r.get(0))
        .unwrap();
    let tx = db.transaction().unwrap();
    {
        let mut insert = tx
            .prepare(
                "INSERT INTO merges(rules, base, ours, theirs, tree, conflicts, time)
                 VALUES(?1, ?2, 'o', 't', 'x', '[]', ?3)",
            )
            .unwrap();
        // Filler, newer than the real ones; the first STEP are the oldest.
        for i in 0..CAP + STEP {
            insert
                .execute(rusqlite::params![
                    rules,
                    format!("fill{i:06}"),
                    t - 7100 + i / 1000
                ])
                .unwrap();
        }
        // Expired: older than two days.
        for i in 0..5 {
            insert
                .execute(rusqlite::params![
                    rules,
                    format!("expired{i}"),
                    t - 3 * 86400
                ])
                .unwrap();
        }
    }
    tx.commit().unwrap();
    db.execute("INSERT INTO stale(change_id) VALUES('')", [])
        .unwrap();
    drop(db);

    lab.quiet(&repo, &["ls"]);

    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let count = |sql: &str| -> i64 { db.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(
        count("SELECT COUNT(*) FROM merges WHERE base LIKE 'expired%'"),
        0
    );
    // Used again by the refresh, so touched, so kept.
    assert_eq!(
        count("SELECT COUNT(*) FROM merges WHERE base NOT LIKE 'fill%'"),
        real
    );
    assert_eq!(
        count(&format!(
            "SELECT COUNT(*) FROM merges WHERE base NOT LIKE 'fill%' AND time > {}",
            t - 60
        )),
        real
    );
    // Over the cap by real + 5 + STEP: the expired, then at most STEP of
    // the least recently used.
    assert_eq!(count("SELECT COUNT(*) FROM merges"), CAP + real);
    assert_eq!(
        count("SELECT COUNT(*) FROM merges WHERE base < 'fill002000' AND base LIKE 'fill%'"),
        0
    );
}
