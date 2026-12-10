use super::*;
use rusqlite::Connection;

#[test]
fn schema_mark_is_nonzero_and_matches_schema_hash() {
    let mark = schema_mark();
    assert_ne!(mark, 0);
    assert_eq!(mark, (fnv(SCHEMA.as_bytes()) & 0x7fff_ffff) as i64);
}

#[test]
fn check_format_messages_cover_format_one_and_unknown_values() {
    assert!(check_format(Some(FORMAT)).is_ok());

    let e1 = check_format(Some("1")).unwrap_err();
    assert_eq!(e1.code, "format");
    assert_eq!(
        e1.message,
        "这个中心是旧格式（1），这一版 aigit 只认格式 2。升级旧中心的代码还没放进这一版；在那之前请用旧版的 aigit 打开它。"
    );

    let e3 = check_format(Some("3")).unwrap_err();
    assert_eq!(e3.code, "format");
    assert_eq!(e3.message, "数据目录的格式是 3，这个程序只认 2。");

    let e_empty = check_format(Some("")).unwrap_err();
    assert_eq!(e_empty.code, "format");
    assert_eq!(e_empty.message, "数据目录的格式是 空，这个程序只认 2。");

    let e_none = check_format(None).unwrap_err();
    assert_eq!(e_none.code, "format");
    assert_eq!(e_none.message, "数据目录的格式是 无，这个程序只认 2。");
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
        "origins_attached",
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
