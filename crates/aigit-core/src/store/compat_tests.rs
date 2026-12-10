use super::*;
use crate::store::{LATE_INDEXES, SCHEMA, fnv, schema_mark};

#[test]
fn schema_mark_incorporates_steps_and_differs_from_schema_only_hashes() {
    let schema_only = (fnv(SCHEMA.as_bytes()) & 0x7fff_ffff) as i64;
    let mark = schema_mark();
    assert_ne!(mark, 0);
    assert_ne!(mark, 1100204805, "must differ from 280b5b0/4d45eaa mark");
    assert_ne!(mark, schema_only, "must differ from SCHEMA-only mark");

    let mut extended = vec![];
    for step in STEPS {
        match step {
            Step::Column { table, col, decl } => extended.push(Step::Column { table, col, decl }),
            Step::ColumnBackfill {
                table,
                col,
                decl,
                backfill,
            } => extended.push(Step::ColumnBackfill {
                table,
                col,
                decl,
                backfill,
            }),
            Step::RebuildCache { table, col, ddl } => {
                extended.push(Step::RebuildCache { table, col, ddl })
            }
            Step::Fill { table, sql } => extended.push(Step::Fill { table, sql }),
        }
    }
    extended.push(col("meta", "extra", "TEXT"));
    let seed = fnv_more(fnv(SCHEMA.as_bytes()), b"\0");
    assert_ne!(hash_slice(seed, STEPS), hash_slice(seed, &extended));
}

#[test]
fn every_migrated_column_is_present_in_schema() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    for step in STEPS {
        let (table, col) = match step {
            Step::Column { table, col, .. }
            | Step::ColumnBackfill { table, col, .. }
            | Step::RebuildCache { table, col, .. } => (*table, *col),
            Step::Fill { .. } => continue,
        };
        let sql =
            format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name=?1)");
        let has: bool = db.query_row(&sql, [col], |r| r.get(0)).unwrap();
        assert!(has, "SCHEMA is missing migrated column {table}.{col}");
    }
}

#[test]
fn schema_indexes_are_used_by_hot_query_plans() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let expected = [
        "changes_state",
        "queue_change",
        "queue_candidate",
        "reverts_landing",
        "rollbacks_target_upto",
        "conflicts_b",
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
    let plan = |sql: &str| -> String {
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let details: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        details.join(" | ")
    };
    assert!(plan("SELECT id FROM changes WHERE state='open'").contains("changes_state"));
    assert!(
        plan("SELECT id FROM queue WHERE change_id='c1' AND kind='land' ORDER BY id DESC LIMIT 1")
            .contains("queue_change")
    );
    assert!(
        plan("UPDATE queue SET state='landed' WHERE candidate='abc' AND state<>'landed'")
            .contains("queue_candidate")
    );
    assert!(plan("SELECT entry FROM reverts WHERE landing='abc'").contains("reverts_landing"));
    assert!(
        plan("SELECT entry FROM rollbacks WHERE target='a' AND upto='b' ORDER BY entry")
            .contains("rollbacks_target_upto")
    );
    let conf_plan = plan("SELECT a, b FROM conflicts WHERE a='c1' OR b='c1'");
    assert!(conf_plan.contains("conflicts_b") && !conf_plan.contains("SCAN conflicts"));
    let res_plan = plan("SELECT id FROM changes WHERE id>='0000' AND id<'0001' LIMIT 2");
    assert!(res_plan.contains("SEARCH changes") && !res_plan.contains("SCAN changes"));
    let latest_open_plan = plan(
        "SELECT v.change_id, v.commit_sha, v.seq, v.tree, v.base FROM versions v
         JOIN changes c ON c.id=v.change_id WHERE c.state='open'
         AND v.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id) ORDER BY v.change_id",
    );
    assert!(latest_open_plan.contains("change_id=? AND seq=?"));
    db.execute_batch(LATE_INDEXES).unwrap();
    let attached = plan(
        "SELECT change_id FROM origins WHERE attached=1 AND machine='m' AND dir_id='d' LIMIT 2",
    );
    assert!(attached.contains("origins_attached"), "{attached}");
    let here = plan(
        "SELECT change_id FROM origins WHERE attached=1 AND machine='m' AND git_dir IS NOT NULL",
    );
    assert!(here.contains("origins_attached"), "{here}");
    let events_plan = plan(
        "SELECT seq, time, kind, change_id, data FROM events
         WHERE seq>0 AND seq<=100 AND (change_id='c1' OR change_id IS NULL)
         ORDER BY seq LIMIT 100",
    );
    assert!(events_plan.contains("events_change_kind"));
    let asked_prefix_plan = plan(
        "SELECT a.request_id, q.id FROM asked a JOIN queue q ON q.id=a.entry
         WHERE a.request_id>='up/m1/' AND a.request_id<'up/m10' AND q.state IN ('queued','asking','waiting','landing')
           AND a.withdrawn=0 AND a.version=q.version",
    );
    assert!(
        asked_prefix_plan.contains("SEARCH a USING INDEX") && !asked_prefix_plan.contains("SCAN a"),
        "{asked_prefix_plan}"
    );
    let asked_entry_plan = plan(
        "SELECT 1 FROM asked WHERE entry=1 AND version='v1' AND withdrawn=0 AND request_id<>'r1'",
    );
    assert!(
        asked_entry_plan.contains("asked_entry") && !asked_entry_plan.contains("SCAN asked"),
        "{asked_entry_plan}"
    );
}

#[test]
fn legacy_merges_without_rules_column_rebuilds_cleanly() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute_batch(
        "DROP TABLE merges;
         CREATE TABLE merges(
           base TEXT NOT NULL, ours TEXT NOT NULL, theirs TEXT NOT NULL,
           tree TEXT NOT NULL, conflicts TEXT NOT NULL, time INTEGER NOT NULL,
           PRIMARY KEY(base, ours, theirs));
         INSERT INTO merges VALUES('b','o','t','x','[]',1);",
    )
    .unwrap();
    columns(&db).unwrap();
    assert!(has_column(&db, "merges", "rules").unwrap());
    let left: i64 = db
        .query_row("SELECT COUNT(*) FROM merges", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn legacy_queue_without_kind_migrates_and_backfills() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute_batch(
        "DROP TABLE queue;
         CREATE TABLE queue(
           id INTEGER PRIMARY KEY AUTOINCREMENT, change_id TEXT NOT NULL, version TEXT NOT NULL,
           message TEXT NOT NULL DEFAULT '', state TEXT NOT NULL, reason TEXT NOT NULL DEFAULT '',
           detail TEXT NOT NULL DEFAULT 'null', candidate TEXT, main_at TEXT,
           attempts INTEGER NOT NULL DEFAULT 0, enqueued INTEGER NOT NULL, updated INTEGER NOT NULL,
           files INTEGER, alarmed INTEGER, request_id TEXT);
         INSERT INTO queue(id, change_id, version, state, enqueued, updated)
           VALUES (1, 'c1', 'v1', 'landed', 1, 1),
                  (2, 'c1', 'v1', 'queued', 2, 2),
                  (3, '', '', 'queued', 3, 3);
         INSERT INTO reverts(entry, landing) VALUES (2, 'm1');
         INSERT INTO rollbacks(entry, target, upto) VALUES (3, 'm0', 'm1');",
    )
    .unwrap();
    columns(&db).unwrap();
    assert!(has_column(&db, "queue", "kind").unwrap());
    let kinds: Vec<(i64, String)> =
        crate::store::rows(&db, "SELECT id, kind FROM queue ORDER BY id", []).unwrap();
    assert_eq!(
        kinds,
        vec![
            (1, "land".to_string()),
            (2, "revert".to_string()),
            (3, "rollback".to_string()),
        ]
    );
}

/// W20 #1: older center `origins` backfills split columns (including `path`)
/// and sets `attached = 1` for every open change including reverted-and-reopened
/// ones (`c3`), matching `apply_legacy_dir_origins`.
#[test]
fn older_origins_and_queue_numbers_are_brought_up() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute_batch(
        "DROP TABLE origins;
         CREATE TABLE origins(change_id TEXT PRIMARY KEY, dir TEXT NOT NULL, time INTEGER NOT NULL);
         INSERT INTO changes(id, title, name, state, created) VALUES
           ('c1', 't', 'n', 'open', 1), ('c2', 't', 'n', 'closed', 1),
           ('c3', 't', 'n', 'open', 1), ('c4', 't', 'n', 'open', 1),
           ('c5', 't', 'n', 'open', 1);
         INSERT INTO origins VALUES
           ('c1', '{\"machine\":\"m\",\"path\":\"/p/1\",\"git_dir\":\"w/1\",\"id\":\"d1\"}', 10),
           ('c2', '{\"machine\":\"m\",\"path\":\"/p/2\",\"git_dir\":\"w/2\",\"id\":\"d2\"}', 10),
           ('c3', '{\"machine\":\"m\",\"path\":\"/p/3\",\"git_dir\":\"w/3\",\"id\":\"d3\"}', 10),
           ('c4', '{\"machine\":\"m\",\"path\":\"/p/4\",\"git_dir\":\"w/4\",\"id\":\"d4\"}', 50),
           ('c5', '{broken', 10);
         INSERT INTO landings(main_commit, change_id, version, created) VALUES
           ('L3', 'c3', 'v3', 5), ('L4', 'c4', 'v4', 5);
         INSERT INTO reverted(landing, main_commit, created) VALUES ('L3', 'R3', 20), ('L4', 'R4', 20);
         INSERT INTO queue(change_id, version, state, enqueued, updated, request_id)
           VALUES ('c1', 'v1', 'queued', 1, 1, 'r1'), ('c1', 'v0', 'landed', 1, 1, NULL);
         INSERT INTO requests(id, digest, response, time) VALUES ('r1', 'd-r1', '{}', 1);",
    )
    .unwrap();
    // Cut short: nothing of it stays.
    {
        let tx =
            rusqlite::Transaction::new_unchecked(&db, rusqlite::TransactionBehavior::Immediate)
                .unwrap();
        apply(&tx).unwrap();
        drop(tx);
    }
    assert!(!has_column(&db, "origins", "attached").unwrap());
    columns(&db).unwrap();
    columns(&db).unwrap(); // idempotent
    type Row = (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        i64,
    );
    let got: Vec<Row> = crate::store::rows(
        &db,
        "SELECT change_id, machine, path, dir_id, git_dir, attached FROM origins ORDER BY change_id",
        [],
    )
    .unwrap();
    let s = |v: &str| Some(v.to_string());
    assert_eq!(
        got,
        vec![
            ("c1".into(), s("m"), s("/p/1"), s("d1"), s("w/1"), 1),
            ("c2".into(), s("m"), s("/p/2"), s("d2"), s("w/2"), 0),
            ("c3".into(), s("m"), s("/p/3"), s("d3"), s("w/3"), 1),
            ("c4".into(), s("m"), s("/p/4"), s("d4"), s("w/4"), 1),
            ("c5".into(), None, None, None, None, 1),
        ]
    );
    let asked: Vec<(String, i64, String, String)> = crate::store::rows(
        &db,
        "SELECT request_id, entry, version, digest FROM asked",
        [],
    )
    .unwrap();
    assert_eq!(asked, vec![("r1".into(), 1, "v1".into(), "d-r1".into())]);
    db.execute_batch(LATE_INDEXES).unwrap();
}

#[test]
fn legacy_landings_without_who_backfill_from_versions() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute_batch(
        "INSERT INTO versions(commit_sha, change_id, seq, tree, base, name, email, title, labels, created, machine, machine_id, agent, head)
           VALUES ('v1', 'c1', 1, 't1', 'b1', 'Alice', 'a@x', 't', '{}', 1, 'box', 'm1', 'claude', NULL);
         INSERT INTO landings(main_commit, change_id, version, created)
           VALUES ('L1', 'c1', 'v1', 2);",
    )
    .unwrap();
    columns(&db).unwrap();
    type WhoRow = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let got: WhoRow = db
        .query_row(
            "SELECT name, email, machine, machine_id, agent FROM landings WHERE main_commit='L1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    let s = |v: &str| Some(v.to_string());
    assert_eq!(got, (s("Alice"), s("a@x"), s("box"), s("m1"), s("claude")));
}

#[test]
fn legacy_versions_without_head_migrates_with_null() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute_batch(
        "DROP TABLE versions;
         CREATE TABLE versions(
           commit_sha TEXT PRIMARY KEY, change_id TEXT NOT NULL, seq INTEGER NOT NULL,
           tree TEXT NOT NULL, base TEXT NOT NULL, name TEXT NOT NULL, email TEXT NOT NULL,
           title TEXT NOT NULL, labels TEXT NOT NULL, created INTEGER NOT NULL,
           machine TEXT, machine_id TEXT, agent TEXT,
           UNIQUE(change_id, seq));
         INSERT INTO versions VALUES
           ('v1', 'c1', 1, 't1', 'b1', 'n', 'e', 'title', '{}', 1, NULL, NULL, NULL);",
    )
    .unwrap();
    columns(&db).unwrap();
    assert!(has_column(&db, "versions", "head").unwrap());
    let head: Option<String> =
        crate::store::one(&db, "SELECT head FROM versions WHERE commit_sha='v1'", [])
            .unwrap()
            .flatten();
    assert_eq!(head, None);
}

#[test]
fn legacy_waiting_ask_cancel_backfills_queue_holders() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute_batch(
        "INSERT INTO queue(id, change_id, version, state, detail, enqueued, updated) VALUES
           (1, 'c1', 'v1', 'waiting', '{\"by\":\"upstream\",\"ask_cancel\":true}', 10, 20),
           (2, 'c2', 'v2', 'waiting', '{\"by\":\"other\",\"ask_cancel\":false}', 10, 25),
           (3, 'c3', 'v3', 'queued', '{\"by\":\"upstream\",\"ask_cancel\":true}', 10, 30),
           (4, 'c4', 'v4', 'waiting', '{\"by\":\"\",\"ask_cancel\":true}', 10, 35);",
    )
    .unwrap();
    columns(&db).unwrap();
    columns(&db).unwrap(); // idempotent
    let rows: Vec<(i64, String, i64)> = crate::store::rows(
        &db,
        "SELECT entry, by, since FROM queue_holders ORDER BY entry, by",
        [],
    )
    .unwrap();
    assert_eq!(rows, vec![(1, "upstream".to_string(), 20)]);
}
