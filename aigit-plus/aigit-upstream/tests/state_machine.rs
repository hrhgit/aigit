//! 回归 #40：多机同步状态机的 5 类恢复与语义修复测试。

mod common;
use aigit_upstream::local::{Ask, State};
use aigit_upstream::mail::MailBox;
use common::{DENY_TEXT, Mach, World};
use rusqlite::{Connection, TransactionBehavior};
use std::time::Duration;

fn land(w: &World, m: &Mach) {
    w.ok(&m.wt, &["land", "--no-wait"]);
    w.local_queue_run(m);
}

// #40.2：请求落 v1 后继续编辑发 v2，同步时应按序补推 v1 再发 v2，v1 精确落地、v2 仍是最新版；
// v1 早已送过、之后发 v2 再请求落 v1 也同样成功。
#[test]
fn intermediate_version_lands_even_after_newer_version_published() {
    let w = World::new("mid-ver");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    land(&w, &a);
    let v2 = w.edit(&a, "f0.txt", 2, "v2")["published"]
        .as_str()
        .unwrap()
        .to_string();
    w.sync(&a);
    w.server_queue_run();
    w.sync(&a);
    assert_eq!(w.server_landings(), vec![v1.clone()], "v1 必须精确落地");
    assert_eq!(w.local_entries(&a)[0]["state"], "landed");
    let shown = w.ok(&w.server, &["show", &change]);
    assert_eq!(
        shown["version"]["commit"],
        v2.as_str(),
        "服务器最新一版仍是 v2：{shown}"
    );
    let seqs: Vec<&str> = shown["all_versions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["commit"].as_str())
        .collect();
    assert_eq!(seqs, vec![v1.as_str(), v2.as_str()], "版本顺序不能倒挂");

    // 场景 B：v2 已经在服务器上了，本机请求落 v2 后又发 v3，同步时 v2 仍能落地。
    land(&w, &a);
    // 注意此时 v2 已被 land；改一版 v3，先同步把 v3 送上，再请求落 v3 并紧接着发 v4。
    let v3 = w.edit(&a, "f0.txt", 3, "v3")["published"]
        .as_str()
        .unwrap()
        .to_string();
    w.sync(&a);
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let v4 = w.edit(&a, "f0.txt", 4, "v4")["published"]
        .as_str()
        .unwrap()
        .to_string();
    w.sync(&a);
    w.server_queue_run();
    w.sync(&a);
    assert!(
        w.server_landings().contains(&v3),
        "已送过的 v3 在发 v4 后仍应落地：{:?}",
        w.server_landings()
    );
    let shown = w.ok(&w.server, &["show", &change]);
    assert_eq!(shown["version"]["commit"], v4.as_str());
}

// #40.3：改动落地关闭后被服务器 revert 重开，本机再次关闭（不发新版）时，
// 服务器和另一台机器都必须跟着关闭，不残留假打开改动与假冲突。
#[test]
fn reverted_change_reclosed_propagates_to_server_and_other_machines() {
    let w = World::new("reopen-reclose");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    w.edit(&a, "f0.txt", 1, "from-alpha");
    let ca = w.change(&a);
    land(&w, &a);
    w.sync(&a);
    w.sync(&b);
    w.server_queue_run();
    let landing = w.main_of(&w.server);
    w.sync(&a);
    // 本机 sync 见工作树与主干齐平，自动以 reason=landed 关闭改动；再同步把关闭送到服务器和 beta。
    w.ok(&a.wt, &["sync"]);
    assert_eq!(w.ok(&a.repo, &["show", &ca])["change"]["state"], "closed");
    w.sync(&a);
    w.sync(&b);
    assert_eq!(w.ok(&w.server, &["show", &ca])["change"]["state"], "closed");
    assert_eq!(w.ok(&b.repo, &["show", &ca])["change"]["state"], "closed");

    // 服务器撤回这次落地 -> 三边主干核对后都把 ca 重新打开。
    w.ok(&w.server, &["revert", &landing, "--no-wait"]);
    w.server_queue_run();
    w.sync(&a);
    w.sync(&b);
    assert_eq!(w.ok(&w.server, &["show", &ca])["change"]["state"], "open");
    assert_eq!(w.ok(&a.repo, &["show", &ca])["change"]["state"], "open");
    assert_eq!(w.ok(&b.repo, &["show", &ca])["change"]["state"], "open");

    // alpha 不发新版本直接再次关闭 ca -> 同步后服务器和 beta 都必须关闭 ca。
    w.ok(&a.repo, &["close", &ca]);
    assert_eq!(w.ok(&a.repo, &["show", &ca])["change"]["state"], "closed");
    w.sync(&a);
    assert_eq!(
        w.ok(&w.server, &["show", &ca])["change"]["state"],
        "closed",
        "服务器必须收到撤回重开后的二次关闭"
    );
    w.sync(&b);
    assert_eq!(
        w.ok(&b.repo, &["show", &ca])["change"]["state"],
        "closed",
        "对端机器必须收到撤回重开后的二次关闭"
    );
    // beta 改同一行不应和已关闭的 ca 产生假冲突。
    w.edit(&b, "f0.txt", 1, "beta-now");
    let conflicts = w.ok(&b.wt, &["status"])["status"]["conflicts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        conflicts.is_empty(),
        "已关闭的远端改动不应残留假冲突：{conflicts:?}"
    );
}

// #40.4：服务器结果是 noop 或 canceled 时，本机队列应分别结成 noop 和 canceled，不扭曲成 rejected。
#[test]
fn server_noop_and_canceled_do_not_become_local_rejected() {
    // 场景 A：server noop（两台机器做出相同修改，beta 先落，alpha 变成 noop）。
    let w = World::new("srv-noop");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    w.edit(&a, "f0.txt", 1, "same-line");
    w.edit(&b, "f0.txt", 1, "same-line");
    land(&w, &b);
    w.sync(&b);
    w.server_queue_run();

    land(&w, &a);
    w.sync(&a);
    w.server_queue_run();
    let sq = w.ok(&w.server, &["queue", "ls", "--all"]);
    assert_eq!(sq["entries"][1]["state"], "noop", "{sq}");
    w.sync(&a);
    w.local_queue_run(&a);
    let local = w.local_entries(&a);
    assert_eq!(
        local[0]["state"], "noop",
        "服务器 noop 本机应自然结成 noop，不能扭曲为 rejected：{local:?}"
    );

    // 场景 B：server canceled（在服务器上取消该排队项）。
    let w = World::new("srv-cancel");
    let a = w.machine("alpha");
    w.edit(&a, "f1.txt", 1, "to-cancel");
    land(&w, &a);
    w.sync(&a);
    let sq = w.ok(&w.server, &["queue", "ls", "--all"]);
    let srv_entry = sq["entries"][0]["entry"].to_string();
    w.ok(&w.server, &["queue", "cancel", &srv_entry]);
    w.sync(&a);
    let local = w.local_entries(&a);
    assert_eq!(
        local[0]["state"], "canceled",
        "服务器 canceled 本机应结成 canceled，不能扭曲为 rejected：{local:?}"
    );
}

// #40.5a：并发写锁下 State::ask() 用 BEGIN IMMEDIATE 走 busy_timeout 等待，不直接报 SQLITE_BUSY。
#[test]
fn ask_waits_for_concurrent_writer_instead_of_immediate_sqlite_busy() {
    let root = std::env::temp_dir().join(format!(
        "aigit-up-busy-{}-{}",
        std::process::id(),
        aigit_plugin_kit::now()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let s1 = State::open(&root).unwrap();
    let root2 = root.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let mut conn = Connection::open(root2.join("upstream/state.db")).unwrap();
        let tx_db = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        tx_db
            .execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES('hold', '1')",
                [],
            )
            .unwrap();
        tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(180));
        tx_db.commit().unwrap();
    });
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let res = s1.ask(Ask {
        entry: 1,
        change: "0123456789abcdef",
        version: "fedcba9876543210",
        reverts: "",
        rollback_to: "",
        who: "",
    });
    holder.join().unwrap();
    assert!(
        res.is_ok(),
        "BEGIN IMMEDIATE 应等待并发写锁完成而非立刻 SQLITE_BUSY：{res:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

// #40.5b：state.db 丢失后同步，从本机 queue 恢复 waiting 项（记成 sending），不重排、不等 reaskAfter。
#[test]
fn deleting_state_db_recovers_local_waiting_entries_immediately() {
    let w = World::new("lost-db");
    let a = w.machine("alpha");
    let v = w.edit(&a, "f0.txt", 1, "recover-me")["published"]
        .as_str()
        .unwrap()
        .to_string();
    land(&w, &a);
    w.deny(true);
    w.sync(&a);
    w.server_queue_run();

    // 删掉本机 upstream/state.db（含 -wal/-shm），模拟库丢失。
    let up = a.repo.join(".git/aigit/upstream");
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        let _ = std::fs::remove_file(up.join(name));
    }

    // 同步一次：应立刻从本机 queue 找回 waiting 项，认下服务器已有结果，不重复排队。
    w.sync(&a);
    w.local_queue_run(&a);
    let srv_entries = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mine: Vec<_> = srv_entries
        .iter()
        .filter(|e| e["version"] == v.as_str())
        .collect();
    assert_eq!(mine.len(), 1, "恢复后绝不能重复排队：{mine:?}");
    let local = w.local_entries(&a);
    assert_eq!(local[0]["state"], "rejected", "{local:?}");
    assert!(
        local[0]["detail"]["message"]
            .as_str()
            .unwrap_or("")
            .contains(DENY_TEXT),
        "{local:?}"
    );
}

// #40.5c：本机和服务器的 mail 表按同一规则清理：已结束的信超过 30 天保留期删除，近期和未结束的保留。
#[test]
fn mail_tables_prune_old_completed_entries_and_keep_recent_or_troubles() {
    let root = std::env::temp_dir().join(format!(
        "aigit-up-prune-{}-{}",
        std::process::id(),
        aigit_plugin_kit::now()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let now = aigit_plugin_kit::now();
    let old = now - 40 * 86400;

    // 1. 本机 state.db：超过 30 天的已结束记录清理，近期已结束和进行中（taken）保留。
    let st = State::open(&root).unwrap();
    st.finish_mail("box1", 1, "done", "ok").unwrap();
    st.finish_mail("box1", 2, "failed", "boom").unwrap();
    st.finish_mail("box1", 3, "done", "ok").unwrap();
    st.mark_mail_taken("box1", 4).unwrap();
    st.db
        .execute(
            "UPDATE mail SET updated=?1 WHERE box_id='box1' AND id IN (1, 2, 4)",
            [old],
        )
        .unwrap();
    assert_eq!(st.prune_mail(now - 30 * 86400).unwrap(), 2);
    assert!(
        st.mail_entry("box1", 1).unwrap().is_none(),
        "过期 done 应清理"
    );
    assert!(
        st.mail_entry("box1", 2).unwrap().is_none(),
        "过期 failed 按同一 30 天规则清理"
    );
    assert!(
        st.mail_entry("box1", 3).unwrap().is_some(),
        "近期已结束待报记录应保留"
    );
    assert!(
        st.mail_entry("box1", 4).unwrap().is_some(),
        "未结束的 taken 记录不得清理"
    );

    // 2. 服务器 mail.db：同一 30 天规则，过期 done/failed 清理，近期 done 与未结束 new 保留。
    let mb = MailBox::open(&root).unwrap();
    let args = vec!["status".to_string()];
    let id_old_done = mb.put_with_stdin("m1", "c1", "/w", &args, None).unwrap();
    let id_old_fail = mb.put_with_stdin("m1", "c2", "/w", &args, None).unwrap();
    let id_old_new = mb.put_with_stdin("m1", "c3", "/w", &args, None).unwrap();
    let id_recent = mb.put_with_stdin("m1", "c4", "/w", &args, None).unwrap();
    mb.done(id_old_done, "done", "ok").unwrap();
    mb.done(id_old_fail, "failed", "boom").unwrap();
    let conn = Connection::open(root.join("upstream/mail.db")).unwrap();
    conn.execute(
        "UPDATE mail SET updated=?1 WHERE id IN (?2, ?3, ?4)",
        rusqlite::params![old, id_old_done, id_old_fail, id_old_new],
    )
    .unwrap();
    drop(conn);
    mb.done(id_recent, "done", "ok").unwrap();
    assert!(
        mb.show(id_old_done).unwrap().is_none(),
        "过期 done 应自动清理"
    );
    assert!(
        mb.show(id_old_fail).unwrap().is_none(),
        "过期 failed 按同一 30 天规则自动清理"
    );
    assert_eq!(
        mb.show(id_old_new).unwrap().map(|m| m.state).as_deref(),
        Some("new"),
        "未结束的 new 不得清理"
    );
    assert_eq!(
        mb.show(id_recent).unwrap().map(|m| m.state).as_deref(),
        Some("done"),
        "近期 done 保留"
    );
    let _ = std::fs::remove_dir_all(&root);
}

// #40.5d：新机器首次同步只拿服务器上仍开着的改动，不把历史所有已关闭改动拉下来再关掉。
#[test]
fn new_machine_first_sync_skips_historical_closed_changes() {
    let w = World::new("newbie-skip-closed");
    let maker = w.machine("alpha");
    for i in 0..10 {
        w.edit(&maker, "f0.txt", 1, &format!("closed-{i}"));
        let cid = w.change(&maker);
        w.ok(&maker.repo, &["close", &cid]);
    }
    w.sync(&maker);
    let mut open_ids = vec![];
    for j in 0..2 {
        let wt = w.root.join(format!("alpha-open-{j}"));
        w.ok(&maker.repo, &["connect", wt.to_str().unwrap()]);
        let m = Mach {
            wt,
            ..maker.clone()
        };
        w.edit(&m, &format!("f{}.txt", j + 1), 1, &format!("open-{j}"));
        open_ids.push(w.change(&m));
    }
    w.sync(&maker);

    let newbie = w.machine("beta");
    let report = w.sync(&newbie);
    assert_eq!(report["imported"], 2, "只拿进 2 个仍开着的改动：{report}");
    let all = w.ok(&newbie.repo, &["ls", "--all"]);
    let ids: Vec<&str> = all["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    assert_eq!(ids.len(), 2, "历史已关闭改动不应被导入：{ids:?}");
    for id in &open_ids {
        assert!(
            ids.contains(&id.as_str()),
            "开放改动 {id} 必须拿到：{ids:?}"
        );
    }
}
