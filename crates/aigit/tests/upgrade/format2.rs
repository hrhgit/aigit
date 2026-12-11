//! Format 2 -> format 3 upgrade. A format-2 center held the format-3 tables
//! plus the projection tables `landings`/`reverted`, row counters with their
//! triggers, `trunk_guard`, `queue.intent` and `trunk_landings.reverted_intent`.
//! The test dresses a live center in those extras, so it needs no old binary.
//! Transitional: same deletion condition as `main.rs`.
use crate::common::{Lab, queued};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;

/// A center with two landings, the first one reverted, and one land entry still queued.
pub(super) fn center(name: &str) -> (Lab, String) {
    let lab = Lab::new(name);
    let repo = lab.repo();
    let (_, c1, _) = queued(&lab, "w1", 2, "one");
    lab.quiet(&repo, &["queue", "run"]);
    let (_, _c2, _) = queued(&lab, "w2", 6, "two");
    lab.quiet(&repo, &["queue", "run"]);
    let first = landings(&lab, &c1)[0]["main_commit"]
        .as_str()
        .unwrap()
        .to_string();
    lab.quiet(&repo, &["revert", &first, "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    queued(&lab, "w3", 9, "three");
    (lab, first)
}

fn landings(lab: &Lab, change: &str) -> Value {
    let r = lab.request(json!({"op": "changes", "ids": [change], "with": ["landings"]}));
    r.json["changes"][0]["landings"].clone()
}

fn all_changes(lab: &Lab) -> Value {
    lab.request(json!({"op": "changes", "with": ["landings", "queue"]}))
        .json["changes"]
        .clone()
}

pub(super) const LANDED_AT: i64 = 1_234_567;

pub(super) fn dress_as_format2(lab: &Lab) {
    let db = Connection::open(lab.data().join("state.db")).unwrap();
    db.execute_batch(&format!(
        "CREATE TABLE landings(
           main_commit TEXT PRIMARY KEY, change_id TEXT NOT NULL, version TEXT NOT NULL,
           created INTEGER NOT NULL, name TEXT, email TEXT, machine TEXT, machine_id TEXT, agent TEXT);
         CREATE INDEX landings_change ON landings(change_id);
         CREATE TABLE reverted(landing TEXT PRIMARY KEY, main_commit TEXT NOT NULL, created INTEGER NOT NULL);
         INSERT INTO landings
           SELECT tl.main_commit, tl.change_id, tl.version, {LANDED_AT}, NULL, NULL, NULL, NULL, NULL
           FROM trunk_landings tl
           JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id;
         INSERT INTO reverted
           SELECT main_commit, reverted_by, {LANDED_AT} FROM trunk_landings WHERE reverted_by IS NOT NULL;
         ALTER TABLE queue ADD COLUMN intent TEXT;
         ALTER TABLE trunk_landings ADD COLUMN reverted_intent TEXT;
         INSERT INTO meta(key, value) VALUES
           ('rows_versions', '3'), ('rows_landings', '2'), ('rows_reverted', '1'),
           ('rows_trunk_landings', '2'), ('trunk_guard', 'x');
         CREATE TRIGGER rows_versions_insert AFTER INSERT ON versions
           BEGIN UPDATE meta SET value=value+1 WHERE key='rows_versions'; END;
         CREATE TRIGGER rows_landings_delete AFTER DELETE ON landings
           BEGIN UPDATE meta SET value=value-1 WHERE key='rows_landings'; END;
         UPDATE meta SET value='2' WHERE key='format';"
    ))
    .unwrap();
}

pub(super) fn one<T: rusqlite::types::FromSql>(db: &Connection, sql: &str) -> T {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn format2_center_upgrades_in_place_keeping_queue_events_and_landing_times() {
    let (lab, first) = center("upgrade-f2");
    let repo = lab.repo();
    let data = lab.data();
    let changes_before = all_changes(&lab);
    let events_before = lab.events();
    let queue_before = lab.quiet(&repo, &["queue", "ls", "--all"]);
    dress_as_format2(&lab);

    let refused = lab.run(&repo, &["ls"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(refused.json["error"], "format", "{}", refused.out);
    assert!(
        refused.json["message"]
            .as_str()
            .unwrap()
            .contains("--upgrade")
    );

    let db_bytes = fs::read(data.join("state.db")).unwrap();
    let dry = lab.quiet(&repo, &["init", "--upgrade", "--dry-run"]);
    assert_eq!(
        (&dry["from"], &dry["to"], &dry["dry_run"]),
        (&json!(2), &json!(3), &json!(true))
    );
    assert_eq!(fs::read(data.join("state.db")).unwrap(), db_bytes);
    assert!(!data.join("state.db.format2").exists());

    let up = lab.quiet(&repo, &["init", "--upgrade"]);
    assert_eq!(
        (&up["from"], &up["to"], &up["dry_run"]),
        (&json!(2), &json!(3), &json!(false))
    );
    let rollback = up["rollback"].as_str().unwrap();
    assert!(rollback.contains("state.db.format2") && !rollback.contains("cli/state.db"));
    let backup = Connection::open(data.join("state.db.format2")).unwrap();
    assert_eq!(
        one::<String>(&backup, "SELECT value FROM meta WHERE key='format'"),
        "2"
    );
    drop(backup);

    let db = Connection::open(data.join("state.db")).unwrap();
    assert_eq!(
        one::<String>(&db, "SELECT value FROM meta WHERE key='format'"),
        "3"
    );
    let leftovers: i64 = one(
        &db,
        "SELECT COUNT(*) FROM sqlite_master
         WHERE type='trigger' OR name IN ('landings', 'reverted', 'landings_change')",
    );
    assert_eq!(leftovers, 0);
    let old_meta: i64 = one(
        &db,
        "SELECT COUNT(*) FROM meta WHERE key LIKE 'rows_%' OR key='trunk_guard'",
    );
    assert_eq!(old_meta, 0);
    let intent_cols: i64 = one(
        &db,
        "SELECT COUNT(*) FROM pragma_table_info('queue') WHERE name='intent'",
    );
    assert_eq!(intent_cols, 0);
    let first_at: i64 = one(
        &db,
        &format!("SELECT created FROM trunk_landings WHERE main_commit='{first}'"),
    );
    assert_eq!(
        first_at, LANDED_AT,
        "landing time carried over from `landings`"
    );
    drop(db);

    assert_eq!(all_changes(&lab), changes_before);
    assert_eq!(lab.quiet(&repo, &["queue", "ls", "--all"]), queue_before);
    let kinds = |evs: &[Value]| -> Vec<Value> { evs.iter().map(|e| e["kind"].clone()).collect() };
    let events_after = lab.events();
    assert_eq!(
        kinds(&events_after[..events_before.len()]),
        kinds(&events_before)
    );
    assert!(
        events_after[events_before.len()..]
            .iter()
            .all(|e| e["kind"] != "landed" && e["kind"] != "reverted"),
        "upgrade must not replay landing history as events"
    );

    // The queued entry still lands after the upgrade.
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(lab.main_line("f.txt", 9), "three");

    let again = lab.quiet(&repo, &["init", "--upgrade"]);
    assert_eq!(
        (
            &again["from"],
            &again["already_current"],
            &again["rollback"]
        ),
        (&json!(3), &json!(true), &Value::Null)
    );
}

// 格式 2 的中心最后看到的主干之后，主干又被挪过（断在引用和库之间，或有人手工
// update-ref）：升级照旧按库里记的 last_main 重算，下一条命令照常核对主干跟上去，
// 不要求先退回旧程序（复审 M-09）。
#[test]
fn format2_upgrade_follows_main_moved_since_last_seen() {
    let (lab, _) = center("upgrade-f2-moved");
    let repo = lab.repo();
    dress_as_format2(&lab);
    let seen = lab.main();
    let tree = format!("{seen}^{{tree}}");
    let moved = lab.git(
        &repo,
        &["commit-tree", &tree, "-p", &seen, "-m", "moved by hand"],
    );
    let moved = moved.trim();
    lab.git(&repo, &["update-ref", "refs/aigit/main", moved, &seen]);
    let up = lab.run(
        &repo,
        &["init", "--upgrade"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(up.code, 0, "{} {}", up.out, up.err);
    assert_eq!(up.json["kernel"]["reconcile"]["main"], json!(seen));
    let db = Connection::open(lab.data().join("state.db")).unwrap();
    assert_eq!(
        one::<String>(&db, "SELECT value FROM meta WHERE key='format'"),
        "3"
    );
    drop(db);
    assert_eq!(lab.main(), moved);
    let advanced: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "main_advanced" && e["data"]["to"] == json!(moved))
        .collect();
    assert_eq!(advanced.len(), 1, "{advanced:?}");
    assert_eq!(advanced[0]["data"]["from"], json!(seen));
}

// 升级在库里一次写完：新发的事件随提交落盘、读者用 on_disk 也看得见，冲突全部
// 标成待重算（复审 M-01/M-02）。别人的触发器留着；库里有升级做不下去的东西时，
// 预演就报错，留底、钩子和配置都还没动（复审 M-12）。
#[test]
fn format2_upgrade_commits_durable_events_and_dry_runs_for_real() {
    let (lab, _) = center("upgrade-f2-durable");
    let repo = lab.repo();
    dress_as_format2(&lab);
    let data = lab.data();
    let db = Connection::open(data.join("state.db")).unwrap();
    db.execute_batch(
        "CREATE INDEX q_intent ON queue(intent);
         CREATE TRIGGER \"someone's \"\"audit\"\"\" AFTER INSERT ON changes BEGIN SELECT 1; END;",
    )
    .unwrap();
    drop(db);
    let dry = lab.run(&repo, &["init", "--upgrade", "--dry-run"], &[], None);
    assert_ne!(dry.code, 0, "{}", dry.out);
    let up = lab.run(&repo, &["init", "--upgrade"], &[], None);
    assert_ne!(up.code, 0, "{}", up.out);
    assert!(!data.join("state.db.format2").exists());

    let db = Connection::open(data.join("state.db")).unwrap();
    db.execute_batch("DROP INDEX q_intent;").unwrap();
    drop(db);
    let cut = lab.run(
        &repo,
        &["init", "--upgrade"],
        &[("AIGIT_FAILPOINT", "upgrade_after_db")],
        None,
    );
    assert_eq!(cut.code, 86, "{} {}", cut.out, cut.err);
    let db = Connection::open(data.join("state.db")).unwrap();
    let last: i64 = one(&db, "SELECT MAX(seq) FROM events");
    let durable: String = one(&db, "SELECT value FROM meta WHERE key='events_durable'");
    assert_eq!(durable, last.to_string());
    let stale: i64 = one(&db, "SELECT COUNT(*) FROM stale WHERE change_id=''");
    assert!(stale > 0, "every conflict is to be computed again");
    let kept: i64 = one(
        &db,
        "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger'",
    );
    assert_eq!(kept, 1, "someone else's trigger stays");
}
