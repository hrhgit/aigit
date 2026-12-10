use super::*;

fn mem_mailbox() -> MailBox {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(&schema()).unwrap();
    crate::compat::migrate_mail_db(&db, BOX_ID_KEY).unwrap();
    MailBox {
        db,
        compat: crate::compat::MailReadCompat::CURRENT,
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

#[test]
fn status_and_mail_cmd_render_unified_state_labels() {
    let cases = [
        ("new", "待领"),
        ("taken", "已取"),
        ("done", "完成"),
        ("failed", "失败"),
        ("aborted", "中断"),
        ("dir_gone", "目录没了"),
        ("mystery", "mystery"),
    ];
    for (raw, label) in cases {
        let item = json!({
            "id": 7,
            "machine": "aaaa1111bbbb2222",
            "change": "cccc3333dddd4444",
            "dir": "/wt/a",
            "args": ["status"],
            "state": raw,
            "result": "detail",
            "dismissed": null,
        });
        let status_text = crate::status::render(&json!({
            "role": "server",
            "installed": true,
            "main": "12345678",
            "machines": [],
            "queue": [],
            "mail_counts": {raw: 1},
            "warnings": [],
            "alarms": [],
            "requests": [],
            "mail": [item],
        }));
        let show_text = crate::mail_cmd::render_show(&item);
        let ls_text = crate::mail_cmd::render_ls(&json!({"mail": [item]}));
        assert!(
            status_text.contains(&format!("目录 /wt/a：{label} detail")),
            "status 展示应使用统一状态文字 {label}（raw={raw}）：\n{status_text}"
        );
        assert!(
            show_text.contains(&format!("信 7：{label}")),
            "mail show 应使用统一状态文字 {label}（raw={raw}）：\n{show_text}"
        );
        assert!(
            ls_text.contains(&format!("#7 [{label}]")),
            "mail ls 应使用统一状态文字 {label}（raw={raw}）：\n{ls_text}"
        );
    }
}

#[test]
fn client_and_server_prune_handle_zero_updated_identically() {
    let root = std::env::temp_dir().join(format!(
        "aigit-up-prune-zero-{}-{}",
        std::process::id(),
        aigit_plugin_kit::now()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let cutoff = 1_000;

    let st = crate::local::State::open(&root).unwrap();
    st.finish_mail("box1", 1, "done", "ok").unwrap();
    st.finish_mail("box1", 2, "failed", "err").unwrap();
    st.mark_mail_taken("box1", 3).unwrap();
    st.db
        .execute("UPDATE mail SET updated = 0 WHERE box_id = 'box1'", [])
        .unwrap();
    let local_pruned = st.prune_mail(cutoff).unwrap();

    let mb = MailBox::open(&root).unwrap();
    let args = vec!["status".to_string()];
    let id1 = mb.put_with_stdin("m1", "c1", "/w", &args, None).unwrap();
    let id2 = mb.put_with_stdin("m1", "c2", "/w", &args, None).unwrap();
    let id3 = mb.put_with_stdin("m1", "c3", "/w", &args, None).unwrap();
    mb.done_for("m1", id1, "done", "ok").unwrap();
    mb.done_for("m1", id2, "failed", "err").unwrap();
    mb.db.execute("UPDATE mail SET updated = 0", []).unwrap();
    let srv_pruned = mb.prune_ended(cutoff).unwrap();

    assert_eq!(
        local_pruned, srv_pruned,
        "客户端与服务器清理 updated=0 已结束行的条件必须一致"
    );
    assert_eq!(local_pruned, 2, "updated=0 的已结束行两边均应清理");
    assert!(
        st.mail_entry("box1", 3).unwrap().is_some(),
        "taken 不应清理"
    );
    assert!(mb.show(id3).unwrap().is_some(), "new 不应清理");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn readonly_mail_compat_drops_expired_columns_and_keeps_meta_compat() {
    let root = std::env::temp_dir().join(format!(
        "aigit-up-mail-ro-compat-{}-{}",
        std::process::id(),
        aigit_plugin_kit::now()
    ));
    let _ = std::fs::remove_dir_all(&root);

    // 1. 缺已过期旧列（stdin/dismissed）的库，只读查询不再兼容嗅探。
    let expired_root = root.join("expired");
    std::fs::create_dir_all(expired_root.join("upstream")).unwrap();
    let conn = Connection::open(expired_root.join("upstream/mail.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE mail(
            id INTEGER PRIMARY KEY AUTOINCREMENT, machine TEXT NOT NULL, change TEXT NOT NULL,
            path TEXT NOT NULL, args TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'new',
            result TEXT NOT NULL DEFAULT '', created INTEGER NOT NULL, updated INTEGER NOT NULL);
         INSERT INTO mail(machine, change, path, args, state, result, created, updated)
            VALUES('m1', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', '/wt', '[\"status\"]', 'failed', 'err', 10, 10);",
    )
    .unwrap();
    drop(conn);
    let expired_mb = MailBox::open_readonly(&expired_root).unwrap().unwrap();
    assert!(
        expired_mb.undone().is_err(),
        "写路径已过期的 stdin/dismissed 旧列不再保留读路径兼容"
    );

    // 2. 仍具 stdin/dismissed 但缺 meta 列和 meta 表的库，通过 compat 正常只读。
    let meta_root = root.join("no-meta");
    std::fs::create_dir_all(meta_root.join("upstream")).unwrap();
    let conn = Connection::open(meta_root.join("upstream/mail.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE mail(
            id INTEGER PRIMARY KEY AUTOINCREMENT, machine TEXT NOT NULL, change TEXT NOT NULL,
            path TEXT NOT NULL, args TEXT NOT NULL, stdin TEXT, state TEXT NOT NULL DEFAULT 'new',
            result TEXT NOT NULL DEFAULT '', created INTEGER NOT NULL, updated INTEGER NOT NULL,
            dismissed INTEGER NOT NULL DEFAULT 0, claim TEXT NOT NULL DEFAULT '');
         INSERT INTO mail(machine, change, path, args, state, result, created, updated)
            VALUES('m1', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', '/wt', '[\"status\"]', 'failed', 'err', 10, 10);",
    )
    .unwrap();
    drop(conn);
    let meta_mb = MailBox::open_readonly(&meta_root).unwrap().unwrap();
    assert_eq!(meta_mb.box_id_opt().unwrap(), None);
    let undone = meta_mb.undone().unwrap();
    assert_eq!(undone.len(), 1);
    assert!(undone[0].meta.is_none());

    // 3. 含 reported 列与 claiming/running 旧状态的 state.db 只读打开仍正常过滤与归一化。
    let state_root = root.join("legacy-state");
    std::fs::create_dir_all(state_root.join("upstream")).unwrap();
    let conn = Connection::open(state_root.join("upstream/state.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE mail(box_id TEXT NOT NULL DEFAULT '', id INTEGER NOT NULL,
             state TEXT NOT NULL, result TEXT NOT NULL DEFAULT '', reported INTEGER NOT NULL DEFAULT 0,
             updated INTEGER NOT NULL DEFAULT 0, claim TEXT NOT NULL DEFAULT '',
             PRIMARY KEY(box_id, id));
         INSERT INTO mail(box_id, id, state, result, reported, updated, claim)
             VALUES('b1', 1, 'done', 'ok', 1, 10, ''),
                   ('b1', 2, 'running', '', 0, 11, 'c2'),
                   ('b1', 3, 'claiming', '', 0, 12, 'c3');",
    )
    .unwrap();
    drop(conn);
    let st = crate::local::State::open_readonly(&state_root)
        .unwrap()
        .unwrap();
    assert!(st.mail_entry("b1", 1).unwrap().is_none());
    assert_eq!(st.mail_entry("b1", 2).unwrap().unwrap().state, "taken");
    assert_eq!(st.mail_entry("b1", 3).unwrap().unwrap().state, "new");
    let unreported = st.unreported_mail(None).unwrap();
    assert_eq!(unreported.len(), 2);
    assert_eq!(unreported[0].id, 2);
    assert_eq!(unreported[0].state, "taken");
    assert_eq!(unreported[1].id, 3);
    assert_eq!(unreported[1].state, "new");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn take_for_and_done_for_enforce_ownership_and_missing_not_found() {
    let mb = mem_mailbox();
    let id = mb
        .put_with_stdin("m1", "c1", "/wt", &["status".into()], None)
        .unwrap();

    // 不存在的信件号和别机的信件号一律报 not_found。
    assert_eq!(mb.take_for("m1", 999, "c").unwrap_err().code, "not_found");
    assert_eq!(mb.take_for("m2", id, "c").unwrap_err().code, "not_found");
    assert_eq!(
        mb.done_for("m1", 999, "done", "ok").unwrap_err().code,
        "not_found"
    );
    assert_eq!(
        mb.done_for("m2", id, "done", "ok").unwrap_err().code,
        "not_found"
    );

    // 本机取信成功、同口令幂等、异口令拒绝；回报一次生效、重复回报返回 false 且不改原结果。
    assert_eq!(mb.take_for("m1", id, "c1").unwrap(), (true, "taken".into()));
    assert_eq!(mb.take_for("m1", id, "c1").unwrap(), (true, "taken".into()));
    assert_eq!(
        mb.take_for("m1", id, "c2").unwrap(),
        (false, "taken".into())
    );
    assert!(mb.done_for("m1", id, "done", "first").unwrap());
    assert!(!mb.done_for("m1", id, "failed", "second").unwrap());
    let rec = mb.show(id).unwrap().unwrap();
    assert_eq!(rec.state, "done");
    assert_eq!(rec.result, "first");
}

#[test]
fn state_open_existing_only_opens_existing_db() {
    let root = std::env::temp_dir().join(format!(
        "aigit-up-state-open-existing-{}-{}",
        std::process::id(),
        aigit_plugin_kit::now()
    ));
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        crate::local::State::open_existing(&root).unwrap().is_none(),
        "state.db 不存在时 open_existing 应返回 None"
    );
    assert!(!root.exists(), "open_existing 不得凭空建目录或 state.db");

    let st = crate::local::State::open(&root).unwrap();
    st.alarm("server_changed", "changed", 1).unwrap();
    drop(st);

    let existing = crate::local::State::open_existing(&root)
        .unwrap()
        .expect("已有 state.db 时 open_existing 应打开成功");
    assert!(existing.delete_alarm("server_changed").unwrap());
    drop(existing);
    let _ = std::fs::remove_dir_all(&root);
}
