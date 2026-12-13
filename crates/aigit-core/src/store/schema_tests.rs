use super::*;
use rusqlite::Connection;

// 缺了主干事实表的中心（手工删表或别的程序建的）补建空表时，水位作废，
// 下次核对从 git 全量重算，不把空表当成算到了主干（复审 M-03）。
#[test]
fn recreating_trunk_tables_drops_the_watermark() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute_batch(
        "INSERT INTO meta VALUES('trunk_main','abc'),('trunk_step','7'),('last_main','abc');",
    )
    .unwrap();
    let keys = |db: &Connection| -> Vec<String> {
        let mut s = db.prepare("SELECT key FROM meta ORDER BY key").unwrap();
        s.query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    ensure_schema(&db, false).unwrap();
    assert_eq!(keys(&db), ["last_main", "trunk_main", "trunk_step"]);
    db.execute_batch("DROP TABLE trunk_positions;").unwrap();
    ensure_schema(&db, false).unwrap();
    assert_eq!(keys(&db), ["last_main"]);
}

#[test]
fn schema_mark_is_nonzero_and_matches_schema_hash() {
    let mark = schema_mark();
    assert_ne!(mark, 0);
    assert_eq!(mark, (fnv(SCHEMA.as_bytes()) & 0x7fff_ffff) as i64);
}

#[test]
fn check_format_messages_cover_format_one_and_unknown_values() {
    assert!(check_format(Some(FORMAT)).is_ok());

    // Transitional upgrade hints, removed together with `store/upgrade/`.
    for old in ["1", "2"] {
        let e = check_format(Some(old)).unwrap_err();
        assert_eq!(e.code, "format");
        assert_eq!(
            e.message,
            format!(
                "这个中心是旧格式（{old}），这一版 aigit 只认格式 3。用 aigit init --upgrade 升级；先看要做什么加 --dry-run。"
            )
        );
    }

    let e4 = check_format(Some("4")).unwrap_err();
    assert_eq!(e4.code, "format");
    assert_eq!(e4.message, "数据目录的格式是 4，这个程序只认 3。");

    let e_empty = check_format(Some("")).unwrap_err();
    assert_eq!(e_empty.code, "format");
    assert_eq!(e_empty.message, "数据目录的格式是 空，这个程序只认 3。");

    let e_none = check_format(None).unwrap_err();
    assert_eq!(e_none.code, "format");
    assert_eq!(e_none.message, "数据目录的格式是 无，这个程序只认 3。");
}

fn query_plan(db: &Connection, sql: &str) -> String {
    let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let details: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    details.join(" | ")
}

#[test]
fn schema_has_expected_tables_and_indexes() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let expected = [
        "changes_state",
        "changes_dir",
        "queue_active",
        "queue_change",
        "queue_candidate",
        "queue_reverts",
        "queue_rollback",
        "verdicts_commit",
        "conflicts_b",
        "stale_change",
        "origins_attached",
        "versions_head",
        "trunk_positions_step",
        "trunk_landings_change",
        "trunk_landings_step",
        "trunk_landings_rev_step",
    ];
    for idx in expected {
        let has: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1)",
                [idx],
                |r| r.get(0),
            )
            .unwrap();
        assert!(has, "missing index {idx}");
    }
    let tables: Vec<String> = {
        let mut stmt = db
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    assert_eq!(tables.len(), 12, "expected 12 kernel tables: {tables:?}");
    for gone in ["origins", "landings", "reverted"] {
        assert!(!tables.iter().any(|t| t == gone), "{tables:?}");
    }
}

#[test]
fn trunk_position_uses_index_lookups() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    assert!(
        query_plan(
            &db,
            "SELECT step, first_parent FROM trunk_positions WHERE sha='tip'"
        )
        .contains("USING PRIMARY KEY")
    );
    assert!(
        query_plan(&db, "SELECT sha FROM trunk_positions WHERE step>42")
            .contains("trunk_positions_step")
    );
}

#[test]
fn schema_indexes_are_used_by_hot_query_plans() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    assert!(query_plan(&db, "SELECT id FROM changes WHERE state='open'").contains("changes_state"));
    let by_dir = query_plan(
        &db,
        "SELECT id FROM changes c WHERE c.dir_id='d' ORDER BY c.created, c.id",
    );
    assert!(
        by_dir.contains("changes_dir") && !by_dir.contains("TEMP B-TREE"),
        "{by_dir}"
    );
    assert!(
        query_plan(&db, "SELECT COUNT(*) FROM queue WHERE outcome IS NULL")
            .contains("queue_active")
    );
    assert!(
        query_plan(
            &db,
            "SELECT id FROM queue WHERE change_id='c1' AND kind='land' ORDER BY id DESC LIMIT 1"
        )
        .contains("queue_change")
    );
    assert!(
        query_plan(
            &db,
            "UPDATE queue SET outcome='landed' WHERE candidate='abc' AND outcome IS NULL"
        )
        .contains("queue_candidate")
    );
    assert!(
        query_plan(
            &db,
            "SELECT id FROM queue WHERE reverts='abc' AND outcome IS NULL"
        )
        .contains("queue_reverts")
    );
    assert!(
        query_plan(
            &db,
            "SELECT id FROM queue WHERE target='a' AND upto='b' ORDER BY id"
        )
        .contains("queue_rollback")
    );
    assert!(
        query_plan(
            &db,
            "SELECT by, decision FROM verdicts WHERE commit_sha='abc'"
        )
        .contains("verdicts_commit")
    );
    let conf_plan = query_plan(&db, "SELECT a, b FROM conflicts WHERE a='c1' OR b='c1'");
    assert!(conf_plan.contains("conflicts_b") && !conf_plan.contains("SCAN conflicts"));
    let res_plan = query_plan(
        &db,
        "SELECT id FROM changes WHERE id>='0000' AND id<'0001' LIMIT 2",
    );
    assert!(res_plan.contains("SEARCH changes") && !res_plan.contains("SCAN changes"));
    let latest_open_plan = query_plan(
        &db,
        "SELECT v.change_id, v.commit_sha, v.seq, v.tree, v.base FROM versions v
         JOIN changes c ON c.id=v.change_id WHERE c.state='open'
         AND v.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id) ORDER BY v.change_id",
    );
    assert!(latest_open_plan.contains("change_id=? AND seq=?"));
    let attached = query_plan(
        &db,
        "SELECT id FROM changes WHERE attached=1 AND machine='m' AND dir_id='d' AND state='open' LIMIT 2",
    );
    assert!(attached.contains("origins_attached"), "{attached}");
    let here = query_plan(
        &db,
        "SELECT id FROM changes WHERE attached=1 AND machine='m' AND state='open' AND git_dir IS NOT NULL",
    );
    assert!(here.contains("origins_attached"), "{here}");
    let by_head = query_plan(
        &db,
        "SELECT change_id FROM versions WHERE head IS NOT NULL AND head IN ('a', 'b')",
    );
    assert!(
        by_head.contains("versions_head") && !by_head.contains("SCAN "),
        "{by_head}"
    );
    let events_plan = query_plan(
        &db,
        "SELECT seq, time, kind, change_id, data FROM events
         WHERE seq>0 AND seq<=100 AND (change_id='c1' OR change_id IS NULL)
         ORDER BY seq LIMIT 100",
    );
    assert!(events_plan.contains("events_change_kind"));
}

#[test]
fn trunk_landings_query_plans_avoid_table_scans() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    assert_indexed_queries(
        &db,
        &[
            (
                "latest_known_live_for_version",
                "SELECT main_commit, created FROM trunk_landings
             WHERE change_id='c1' AND version='v1' AND reverted_by IS NULL
             ORDER BY step_no DESC, batch_ord DESC LIMIT 1",
                "trunk_landings_change",
            ),
            (
                "version_live_commits",
                "SELECT tl.main_commit, tl.step_no, tl.on_first_parent FROM trunk_landings tl
             WHERE tl.change_id='c1' AND tl.version='v1'
               AND tl.step_no<=7 AND (tl.reverted_by IS NULL OR tl.reverted_step>7)
             ORDER BY tl.step_no, tl.batch_ord",
                "trunk_landings_change",
            ),
            (
                "batch_change_landings",
                "SELECT tl.change_id, tl.version, tl.main_commit, tl.reverted_by, v.head
             FROM trunk_landings tl
             JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
             WHERE tl.change_id IN ('c1', 'c2')
               AND (tl.reverted_step IS NOT tl.step_no
                    OR tl.machine_id=(SELECT value FROM meta WHERE key='machine'))
             ORDER BY tl.change_id, tl.step_no, tl.batch_ord",
                "trunk_landings_change",
            ),
            (
                "last_landing_with_versions_exists",
                "SELECT tl.main_commit FROM trunk_landings tl
             WHERE tl.change_id='c1' AND tl.reverted_by IS NULL
               AND EXISTS(SELECT 1 FROM versions lv
                          WHERE lv.commit_sha=tl.version AND lv.change_id=tl.change_id)
             ORDER BY tl.step_no DESC, tl.batch_ord DESC LIMIT 1",
                "trunk_landings_change",
            ),
            (
                "latest_live_landed_version",
                "SELECT tl.main_commit, tl.version, lv.tree, lv.base, tl.step_no, lv.seq
             FROM trunk_landings tl
             JOIN versions lv ON lv.commit_sha=tl.version AND lv.change_id=tl.change_id
             WHERE tl.change_id='c1' AND lv.seq<=10
               AND tl.step_no<=7 AND (tl.reverted_by IS NULL OR tl.reverted_step>7)
             ORDER BY tl.step_no DESC, tl.batch_ord DESC LIMIT 1",
                "trunk_landings_change",
            ),
            (
                "earlier_landings_on",
                "SELECT tl.main_commit, tl.step_no, lv.tree, tl.reverted_by, tl.reverted_step
             FROM trunk_landings tl
             JOIN versions lv ON lv.commit_sha=tl.version AND lv.change_id=tl.change_id
             WHERE tl.change_id='c1' AND lv.base='b' AND lv.seq<10 AND tl.step_no<=7
             ORDER BY tl.step_no DESC, tl.batch_ord DESC",
                "trunk_landings_change",
            ),
            (
                "promote_on_publish",
                "SELECT main_commit, reverted_by, name, email, machine, machine_id, agent
             FROM trunk_landings
             WHERE change_id='c1' AND version='v1'
             ORDER BY step_no, batch_ord",
                "trunk_landings_change",
            ),
        ],
    );
}

#[test]
fn rollback_and_undo_query_plans_avoid_table_scans() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    assert_indexed_queries(
        &db,
        &[
            (
                "rollback_live_between_steps",
                "SELECT main_commit FROM trunk_landings WHERE step_no>1 AND step_no<=10 AND reverted_by IS NULL ORDER BY step_no, batch_ord",
                "trunk_landings_step",
            ),
            (
                "undo_step",
                "DELETE FROM trunk_landings WHERE step_no>10",
                "trunk_landings_step",
            ),
            (
                "undo_reverted_step",
                "UPDATE trunk_landings SET reverted_by=NULL, reverted_step=NULL WHERE reverted_step>10",
                "trunk_landings_rev_step",
            ),
        ],
    );
}

fn assert_indexed_queries(db: &Connection, cases: &[(&str, &str, &str)]) {
    for &(name, sql, expected_idx) in cases {
        let p = query_plan(db, sql);
        assert!(
            p.contains(expected_idx) && !p.contains("SCAN "),
            "{name}: expected {expected_idx} without SCAN, got: {p}"
        );
    }
}

// machine_id 与 Store::changed 优先命中进程内缓存；git.rest() 后规则变化会重新触发 same_rules 清理。
#[test]
fn store_caches_machine_id_and_changed_in_memory_before_sqlite() {
    use std::process::Command;
    let dir = std::env::temp_dir().join(format!(
        "aigit-core-mem-cache-{}-{}",
        std::process::id(),
        crate::platform::now()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| -> String {
        let out = Command::new("git")
            .current_dir(&dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {:?}", out.stderr);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    git(&["add", "a.txt"]);
    git(&["commit", "-q", "-m", "one"]);
    let c1 = git(&["rev-parse", "HEAD"]);
    std::fs::write(dir.join("extra.txt"), "hello\n").unwrap();
    git(&["add", "extra.txt"]);
    git(&["commit", "-q", "-m", "two"]);
    let c2 = git(&["rev-parse", "HEAD"]);
    let t1 = git(&["rev-parse", &format!("{c1}^{{tree}}")]);
    let t2 = git(&["rev-parse", &format!("{c2}^{{tree}}")]);

    let store = crate::store::Store::init(&dir.join(".git"), &dir, None).unwrap();
    let id1 = store.machine_id().unwrap();
    let db2 = Connection::open(store.dir.join("state.db")).unwrap();
    db2.execute("UPDATE meta SET value='other' WHERE key='machine'", [])
        .unwrap();
    assert_eq!(store.machine_id().unwrap(), id1);

    let diff1 = store.changed(&t1, &t2).unwrap();
    assert!(
        diff1.contains(&("extra.txt".to_string(), false)),
        "{diff1:?}"
    );
    db2.execute("DELETE FROM diffs", []).unwrap();
    let before_gits = store.git.started();
    let diff2 = store.changed(&t1, &t2).unwrap();
    assert_eq!(diff2, diff1);
    assert_eq!(store.git.started(), before_gits);
    let sqlite_rows: i64 = db2
        .query_row("SELECT COUNT(*) FROM diffs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        sqlite_rows, 0,
        "L1 memory hit must not re-query/write SQLite"
    );

    let fp1 = store.policy().unwrap().fingerprint.clone();
    git(&["config", "merge.default", "union"]);
    store.git.rest();
    store.reconcile().unwrap();
    let fp2 = store.policy().unwrap().fingerprint.clone();
    assert_ne!(fp1, fp2);

    drop(db2);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn existing_format_three_adds_stale_index_without_losing_pending_work() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute_batch("DROP INDEX stale_change; INSERT INTO stale(change_id) VALUES(''),('a');")
        .unwrap();
    assert!(!schema_is_current(&db).unwrap());
    ensure_schema(&db, false).unwrap();
    assert!(schema_is_current(&db).unwrap());
    let pending: i64 = db
        .query_row("SELECT count(*) FROM stale", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pending, 2);
}
