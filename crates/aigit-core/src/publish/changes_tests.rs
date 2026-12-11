use super::*;
use crate::request;
use crate::store::SCHEMA;
use rusqlite::trace::{TraceEvent, TraceEventCodes};
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn changes_query_plans_use_indexes_without_table_scans() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let plan = |sql: &str| -> String {
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        stmt.query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect::<Vec<_>>()
            .join(" | ")
    };
    for with_dir in [false, true] {
        let by_id = plan(&base_select_sql(with_dir, "WHERE c.id='0123456789abcdef'"));
        assert!(!by_id.contains("SCAN "), "unexpected scan in ids: {by_id}");
        let open = plan(&base_select_sql(
            with_dir,
            "WHERE c.state='open' ORDER BY c.created, c.id",
        ));
        assert!(
            open.contains("changes_state") && !open.contains("SCAN "),
            "unexpected plan in open: {open}"
        );
        let all = plan(&base_select_sql(with_dir, "ORDER BY c.created, c.id"));
        // Only the outer `changes` table is scanned for `all: true`; every join/subquery uses an index.
        let scans: Vec<&str> = all
            .split(" | ")
            .filter(|step| step.contains("SCAN "))
            .collect();
        assert_eq!(scans.len(), 1, "expected only outer scan in all: {all}");
        assert!(scans[0].contains("SCAN c"), "unexpected scan in all: {all}");

        let attached = plan(&base_select_sql(
            with_dir,
            "WHERE c.attached=1 AND c.machine='m1' AND c.state='open' ORDER BY c.created, c.id",
        ));
        assert!(
            attached.contains("origins_attached") && !attached.contains("SCAN "),
            "unexpected plan in attached: {attached}"
        );

        let attached_dir = plan(&base_select_sql(
            with_dir,
            "WHERE c.attached=1 AND c.machine='m1' AND c.state='open' AND c.dir_id='d1' ORDER BY c.created, c.id",
        ));
        assert!(
            (attached_dir.contains("origins_attached") || attached_dir.contains("changes_dir"))
                && !attached_dir.contains("SCAN "),
            "unexpected plan in attached+dir_id: {attached_dir}"
        );

        let heads = plan(&base_select_sql(
            with_dir,
            "WHERE c.id IN (SELECT change_id FROM versions WHERE head IS NOT NULL AND head IN ('h1','h2')) ORDER BY c.created, c.id",
        ));
        assert!(
            heads.contains("versions_head") && !heads.contains("SCAN "),
            "unexpected plan in heads: {heads}"
        );
    }
}

fn init_temp_store_with_five_changes(tag: &str) -> (std::path::PathBuf, Store, Vec<String>) {
    let dir = std::env::temp_dir().join(format!(
        "aigit-{tag}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.name", "T"]);
    run(&["config", "user.email", "t@t"]);
    std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-m", "init"]);

    let common = Store::common_dir(&dir).unwrap();
    let store = Store::init(&common, &dir, Some("main")).unwrap();
    let main = store.reconcile().unwrap();
    let base_tree = store.git.tree_of(&main).unwrap();

    let mut ids = Vec::new();
    for i in 0..5 {
        let cid = format!("{:032x}", i + 1);
        let msg = format!("c{i}\n\nAigit-Change: {cid}\n");
        let commit = store
            .git
            .commit_tree(
                &base_tree,
                &[&main],
                &msg,
                &store.git.ident(),
                1_700_000_000 + i,
            )
            .unwrap();
        request::handle(
            &store,
            &json!({"protocol": 2, "op": "publish", "change": cid, "commit": commit}),
        )
        .unwrap();
        ids.push(cid);
    }
    (dir, store, ids)
}

#[test]
fn changes_sql_statement_counts_stay_within_baseline() {
    static COUNT: AtomicUsize = AtomicUsize::new(0);

    let (dir, store, ids) = init_temp_store_with_five_changes("changes-sql");
    // Warm durable_events and reconcile cache (steady-state hot path).
    request::handle(
        &store,
        &json!({"protocol": 2, "op": "changes", "ids": [&ids[0]]}),
    )
    .unwrap();

    let measure = |req: Value| -> usize {
        COUNT.store(0, Ordering::Relaxed);
        store.db.trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(|ev| {
                if let TraceEvent::Stmt(_, sql) = ev
                    && !sql.starts_with("BEGIN")
                    && !sql.starts_with("COMMIT")
                    && !sql.starts_with("PRAGMA")
                {
                    COUNT.fetch_add(1, Ordering::Relaxed);
                }
            }),
        );
        request::handle(&store, &req).unwrap();
        store.db.trace_v2(TraceEventCodes::empty(), None);
        COUNT.load(Ordering::Relaxed)
    };

    // Baselines captured before merge:
    // latest ids(1)=5, latest ids(5)=17, latest open(5)=18, status(1)=10, show(1)=12.
    let ids1 = measure(json!({"protocol": 2, "op": "changes", "ids": [&ids[0]]}));
    let ids5 = measure(json!({"protocol": 2, "op": "changes", "ids": &ids}));
    let ids5_dir = measure(json!({"protocol": 2, "op": "changes", "ids": &ids, "with": ["dir"]}));
    let open5 = measure(json!({"protocol": 2, "op": "changes", "open": true}));
    let open5_dir = measure(json!({"protocol": 2, "op": "changes", "open": true, "with": ["dir"]}));
    let status1 = measure(json!({
        "protocol": 2, "op": "changes", "ids": [&ids[0]],
        "with": ["conflicts", "landings", "queue"],
    }));
    let show1 = measure(json!({
        "protocol": 2, "op": "changes", "ids": [&ids[0]],
        "with": ["versions", "conflicts", "landings", "queue", "dir"],
    }));
    assert!(ids1 <= 5, "ids(1) used {ids1} SQL statements (baseline 5)");
    assert!(
        ids5 <= 17,
        "ids(5) used {ids5} SQL statements (baseline 17)"
    );
    assert!(
        ids5_dir <= 17,
        "ids(5)+dir used {ids5_dir} SQL statements (baseline 17)"
    );
    assert!(
        open5 <= 18,
        "open(5) used {open5} SQL statements (baseline 18)"
    );
    assert!(
        open5_dir <= 18,
        "open(5)+dir used {open5_dir} SQL statements (baseline 18)"
    );
    assert!(
        status1 <= 10,
        "status-like(1) used {status1} SQL statements (baseline 10)"
    );
    assert!(
        show1 <= 12,
        "show-like(1) used {show1} SQL statements (baseline 12)"
    );
    let main_empty = measure(json!({"protocol": 2, "op": "main", "on_disk": true}));
    assert_eq!(
        main_empty, 1,
        "op:main with on_disk:true on empty queue must execute exactly 1 SQL query (got {main_empty})"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
