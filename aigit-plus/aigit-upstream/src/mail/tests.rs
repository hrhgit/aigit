use super::*;

fn mem_mailbox() -> MailBox {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    crate::compat::migrate_mail_db(&db, BOX_ID_KEY).unwrap();
    MailBox {
        db,
        has_stdin: true,
        has_dismissed: true,
        has_meta: true,
        has_meta_table: true,
    }
}

fn query_plan(db: &Connection, sql: &str, params: impl rusqlite::Params) -> String {
    let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let rows = stmt
        .query_map(params, |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    rows.join(" | ")
}

/// 回归 #54/#70：`undone()` 和 `pending()` 走部分索引，不随历史 `done`/已清除信件数全表扫描。
#[test]
fn undone_and_pending_use_partial_indexes_over_many_done_mails() {
    let mb = mem_mailbox();
    let plan_undone = query_plan(
        &mb.db,
        "SELECT id, machine, change, path, args, state, result, created, dismissed FROM mail WHERE state != 'done' AND dismissed = 0 ORDER BY id",
        [],
    );
    assert!(
        plan_undone.contains("mail_undone_active"),
        "undone 应命中部分索引 mail_undone_active：{plan_undone}"
    );
    let plan_pending = query_plan(
        &mb.db,
        "SELECT id, machine, change, path, args, state, result, created, dismissed FROM mail WHERE machine=?1 AND state IN ('new', 'taken') ORDER BY id",
        ["m0"],
    );
    assert!(
        plan_pending.contains("mail_pending_active"),
        "pending 应命中部分索引 mail_pending_active：{plan_pending}"
    );

    let args = json!(["agent", "tell", "--key", "aigit-test", "--text", "fix"]).to_string();
    let tx = mb.db.unchecked_transaction().unwrap();
    {
        let mut ins = tx
            .prepare("INSERT INTO mail(machine, change, path, args, state, result, created, updated) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 1, 1)")
            .unwrap();
        for i in 0..5_000 {
            ins.execute(params![
                format!("m{}", i % 4),
                format!("{i:032x}"),
                "/wt",
                &args,
                "done",
                "ok"
            ])
            .unwrap();
        }
        for state in ["new", "failed", "aborted"] {
            ins.execute(params!["m0", "a".repeat(32), "/wt", &args, state, "err"])
                .unwrap();
        }
    }
    tx.commit().unwrap();

    let t0 = std::time::Instant::now();
    let undone = mb.undone().unwrap();
    let dt_undone = t0.elapsed();
    assert_eq!(undone.len(), 3);
    assert_eq!(
        undone.iter().map(|m| m.state.as_str()).collect::<Vec<_>>(),
        vec!["new", "failed", "aborted"]
    );
    let failed_id = undone[1].id;
    mb.dismiss(failed_id, "failed").unwrap();
    assert_eq!(mb.undone().unwrap().len(), 2, "已清除的信跳过 undone");
    assert_eq!(mb.pending("m0").unwrap().len(), 1);
    assert!(
        dt_undone < std::time::Duration::from_millis(200),
        "5000 条已完成信下 undone() 不应全表扫描：{dt_undone:?}"
    );
}

/// 回归：无 `meta` 列的旧版 `mail.db` 经 `MailBox::open` 在线迁移补齐 `meta` 与 `box_id`。
#[test]
fn old_mail_db_migrates_meta_column() {
    let root = std::env::temp_dir().join(format!(
        "aigit-up-mail-mig-{}-{}",
        std::process::id(),
        aigit_plugin_kit::now()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let up = root.join("upstream");
    std::fs::create_dir_all(&up).unwrap();
    let db = Connection::open(up.join("mail.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE mail(
             id INTEGER PRIMARY KEY AUTOINCREMENT, machine TEXT NOT NULL, change TEXT NOT NULL,
             path TEXT NOT NULL, args TEXT NOT NULL, stdin TEXT, state TEXT NOT NULL DEFAULT 'new',
             result TEXT NOT NULL DEFAULT '', created INTEGER NOT NULL, updated INTEGER NOT NULL,
             dismissed INTEGER NOT NULL DEFAULT 0, claim TEXT NOT NULL DEFAULT '');
         INSERT INTO mail(machine, change, path, args, state, result, created, updated)
             VALUES('m1', 'cccccccc', '/wt', '[\"status\"]', 'failed', 'boom', 100, 101);
         INSERT INTO mail(machine, change, path, args, state, result, created, updated)
             VALUES('m1', 'dddddddd', '/wt', '[\"status\"]', 'new', '', 102, 102);",
    )
    .unwrap();
    drop(db);

    let mb = MailBox::open(&root).unwrap();
    assert_eq!(mb.box_id().unwrap().len(), 32, "旧库迁移应补齐持久 box_id");
    let undone = mb.undone().unwrap();
    assert_eq!(undone.len(), 2);
    assert_eq!(undone[0].dismissed, 0);
    assert_eq!(mb.dismiss(1, "failed").unwrap(), "mail:failed:1");
    assert_eq!(mb.undone().unwrap().len(), 1);
    let all = mb
        .list(&MailFilter {
            all: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(all.len(), 2, "审计记录必须保留");
    assert!(all[0].dismissed > 0);
    assert!(all[0].stdin.is_none());
    let id3 = mb
        .put_full(
            "m1",
            "eeeeeeee",
            "/wt",
            &["status".into()],
            Some("a.rs\n"),
            Some(&json!({"confirm_only": true})),
        )
        .unwrap();
    let m3 = mb.show(id3).unwrap().unwrap();
    assert_eq!(m3.stdin.as_deref(), Some("a.rs\n"));
    assert_eq!(m3.meta, Some(json!({"confirm_only": true})));
    let _ = std::fs::remove_dir_all(&root);
}

// 审查“拿不准”#1：open_db 显式设 PRAGMA synchronous=FULL（数值 2），保证取信和 sending 落盘。
#[test]
fn open_db_sets_synchronous_full() {
    let root = std::env::temp_dir().join(format!(
        "aigit-up-sync-full-{}-{}",
        std::process::id(),
        aigit_plugin_kit::now()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let st = crate::local::State::open(&root).unwrap();
    let mb = MailBox::open(&root).unwrap();
    let srv = crate::server_state::ServerState::open(&root).unwrap();
    for db in [&st.db, &mb.db] {
        let sync: i64 = db
            .query_row("PRAGMA synchronous", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sync, 2, "PRAGMA synchronous 应为 FULL(2)");
    }
    drop(srv);
    let _ = std::fs::remove_dir_all(&root);
}
