//! 回归统一作废规则（items 1–6）：
//! - 服务器连不上时作废不发生，下一轮连上后补上并记入服务器 `withdrawn_requests`；
//! - 换服务器（`server_changed`）时 `canceled` 变回 `want_cancel`、`rejected` 删掉；
//! - 旧版升级迁移（`state.db` 未验证 `denials` 与 `server.db` 旧 `sessions.epoch`）。

mod common;

use aigit_plugin_kit::git::Git;
use aigit_upstream::link::{Link, LinkError, LinkResult};
use aigit_upstream::local::{Denial, State};
use aigit_upstream::server::{ConnSession, Server};
use aigit_upstream::server_state::ServerState;
use common::World;
use serde_json::{Value, json};
use std::path::Path;

struct FailCancelLink {
    server: Server,
    conn: ConnSession,
    fail_cancel: bool,
}

impl FailCancelLink {
    fn new(w: &World) -> Self {
        Self {
            server: w.open_server(),
            conn: ConnSession::default(),
            fail_cancel: true,
        }
    }
}

impl Link for FailCancelLink {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        if self.fail_cancel && req["op"] == "cancel" {
            return Err(LinkError::Down("simulated offline on cancel".into()));
        }
        Ok(self.server.handle_in_session(&mut self.conn, &req))
    }
    fn pushes(&mut self) -> Vec<Value> {
        vec![]
    }
    fn push(&mut self, _refspecs: &[String]) -> LinkResult<()> {
        Ok(())
    }
    fn fetch(&mut self, _refspecs: &[String]) -> LinkResult<()> {
        Ok(())
    }
}

struct DirectServerLink {
    server: Server,
    conn: ConnSession,
    local_run: aigit_upstream::run::Runner,
    remote_path: String,
}

impl DirectServerLink {
    fn new(w: &World, server: Server, repo: &Path, remote_path: &Path) -> Self {
        Self {
            server,
            conn: ConnSession::default(),
            local_run: w.runner(repo),
            remote_path: remote_path.to_string_lossy().into_owned(),
        }
    }
}

impl Link for DirectServerLink {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        Ok(self.server.handle_in_session(&mut self.conn, &req))
    }
    fn pushes(&mut self) -> Vec<Value> {
        vec![]
    }
    fn push(&mut self, refspecs: &[String]) -> LinkResult<()> {
        let mut args = vec!["push", "-q", self.remote_path.as_str()];
        args.extend(refspecs.iter().map(String::as_str));
        let out = self
            .local_run
            .git(&args)
            .map_err(|e| LinkError::Down(e.message))?;
        if out.code != 0 {
            return Err(LinkError::Down(out.stderr));
        }
        Ok(())
    }
    fn fetch(&mut self, refspecs: &[String]) -> LinkResult<()> {
        let mut args = vec!["fetch", "-q", "--no-tags", self.remote_path.as_str()];
        args.extend(refspecs.iter().map(String::as_str));
        let out = self
            .local_run
            .git(&args)
            .map_err(|e| LinkError::Down(e.message))?;
        if out.code != 0 {
            return Err(LinkError::Down(out.stderr));
        }
        Ok(())
    }
}

fn machine_id(w: &World, m: &common::Mach) -> String {
    w.aigit(&m.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string()
}

/// 服务器连不上时作废不发生（不写 `denials`、不清 `want_cancel`），下一轮连上后补上并记入服务器撤回表。
#[test]
fn offline_blocks_invalidation_and_next_round_completes_it() {
    let w = World::new("retire-offline");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "offline-retire-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);

    // 本机排队落 v1（未推到服务器），再发 v2 直接推上服务器，触发路径 #4（SERVER_AHEAD_DENY）。
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e1 = w.local_entries(&a)[0]["entry"].as_i64().unwrap();
    let v2 = w.edit(&a, "f0.txt", 2, "offline-retire-v2")["published"]
        .as_str()
        .unwrap()
        .to_string();
    w.git(
        &a.repo,
        &[
            "push",
            "-q",
            "origin",
            &format!("{v2}:refs/aigit/v/{change}/{v2}"),
        ],
    );
    let pub2 = w.aigit_in(
        &w.server,
        &["request"],
        Some(&json!({"op": "publish", "change": change, "commit": v2}).to_string()),
    );
    assert_eq!(pub2.code, 0, "{}", pub2.out);

    let mid = machine_id(&w, &a);
    let rid1 = format!("up/{mid}/{e1}/land/{v1}");
    let orphan_wc = format!("up/{mid}/999/land/deadbeef");

    let git_a = Git::discover(&a.repo, false).unwrap();
    State::open(&git_a.data_dir)
        .unwrap()
        .note_want_cancel(&orphan_wc)
        .unwrap();

    // 第 1 轮：cancel 遇断网 -> 既不写 denials，也不清孤立 want_cancel，本机条目留在 waiting。
    let mut m = w.open_machine(&a);
    let mut link = FailCancelLink::new(&w);
    assert!(m.pass(&mut link).is_err(), "cancel 断网应中止本轮同步");
    link.conn.disconnect();
    let ro = State::open_readonly(&git_a.data_dir).unwrap().unwrap();
    assert!(
        ro.has_want_cancel(&orphan_wc).unwrap(),
        "断网时孤立 want_cancel 不得被清除"
    );
    assert!(
        ro.denial(&rid1).unwrap().is_none(),
        "断网时不得提前写 denials"
    );
    drop(ro);
    assert_eq!(w.local_entries(&a)[0]["state"], "waiting");

    // 下一轮连上后，两项作废均先在服务器撤回再收尾。
    w.sync(&a);
    w.local_queue_run(&a);
    let ro2 = State::open_readonly(&git_a.data_dir).unwrap().unwrap();
    assert!(
        !ro2.has_want_cancel(&orphan_wc).unwrap(),
        "连上后孤立 want_cancel 应已在服务器撤回并清除"
    );
    drop(ro2);
    assert_eq!(
        w.local_entries(&a)[0]["state"],
        "rejected",
        "连上后 SERVER_AHEAD_DENY 应先在服务器撤回再在本机拒收"
    );

    // 核实服务器已永久记下 rid1 与 orphan_wc 的撤回。
    for rid in [&rid1, &orphan_wc] {
        let got = w.aigit_in(
            &w.server,
            &["request"],
            Some(&json!({"op": "entry", "request_id": rid}).to_string()),
        );
        assert_eq!(got.code, 0, "{}", got.out);
        assert_eq!(got.json["withdrawn"], true, "服务器应记下撤回：{}", got.out);
    }
}

/// 换服务器（`server_changed`）时，`canceled` 变回 `want_cancel`（用户取消意图不丢），
/// `rejected` 删掉（下一轮在新服务器上重新判）。
#[test]
fn server_changed_converts_canceled_denial_to_want_cancel_and_clears_rejected() {
    let w = World::new("retire-server-changed");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "cancel-on-srv1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e1 = w.local_entries(&a)[0]["entry"].as_i64().unwrap();

    // 第二个改动在独立工作目录排队。
    let wt2 = w.root.join("alpha-w2");
    w.ok(&a.repo, &["connect", wt2.to_str().unwrap()]);
    std::fs::write(wt2.join("f1.txt"), "reject-on-srv1\n").unwrap();
    let v2 = w.ok(&wt2, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    w.ok(&wt2, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e2 = w.local_entries(&a)[1]["entry"].as_i64().unwrap();

    // 先同步一次服务器 1 记下 server_machine，再在 state.db 写入一条 Canceled 与一条 Rejected denial。
    let mid = machine_id(&w, &a);
    let rid1 = format!("up/{mid}/{e1}/land/{v1}");
    let rid2 = format!("up/{mid}/{e2}/land/{v2}");
    let git_a = Git::discover(&a.repo, false).unwrap();
    {
        let mut m = w.open_machine(&a);
        let mut l1 = DirectServerLink::new(&w, w.open_server(), &a.repo, &w.server);
        m.pass(&mut l1).unwrap();
        l1.conn.disconnect();
    }
    {
        let st = State::open(&git_a.data_dir).unwrap();
        st.set_canceled_denial(&rid1).unwrap();
        st.set_denial(&rid2, "旧服务器拒绝").unwrap();
    }

    // 建第二台独立服务器 server2（不同 server_machine）。
    let server2_path = w.root.join("server2.git");
    w.git(
        &w.root,
        &[
            "clone",
            "-q",
            "--bare",
            w.server.to_str().unwrap(),
            server2_path.to_str().unwrap(),
        ],
    );
    w.ok(&server2_path, &["init"]);
    let server2 = Server::open_with(&server2_path, w.runner(&server2_path)).unwrap();

    // 切到 server2 同步一轮：
    // - rid1 原为 Canceled -> 变回 want_cancel -> 在 server2 上撤回并取消本机 e1（绝不送去落地）；
    // - rid2 原为 Rejected -> 删掉 -> 重新送到 server2 排队并可正常落地。
    {
        let mut m = w.open_machine(&a);
        let mut l2 = DirectServerLink::new(&w, server2, &a.repo, &server2_path);
        m.pass(&mut l2).unwrap();
        l2.conn.disconnect();
    }

    let entries = w.local_entries(&a);
    assert_eq!(
        entries[0]["state"], "canceled",
        "换服后原 Canceled denial 必须转回 want_cancel 并在新服取消：{entries:?}"
    );
    assert_eq!(
        entries[1]["state"], "waiting",
        "换服后原 Rejected denial 应被删掉并在新服重新排队：{entries:?}"
    );

    // server2 已把 rid1 记进撤回表，且队列里只有 v2。
    let srv2_rid1 = w.aigit_in(
        &server2_path,
        &["request"],
        Some(&json!({"op": "entry", "request_id": rid1}).to_string()),
    );
    assert_eq!(srv2_rid1.json["withdrawn"], true, "{}", srv2_rid1.out);
    w.ok(&server2_path, &["queue", "run"]);
    let srv2_q = w.ok(&server2_path, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .cloned()
        .unwrap();
    assert_eq!(srv2_q.len(), 1, "server2 队列只应有 v2：{srv2_q:?}");
    assert_eq!(srv2_q[0]["version"], v2);
    assert_eq!(srv2_q[0]["state"], "landed");
}

/// 升级迁移（客户端）：`state.db` 旧版未核实的 `denials`（无 `denials_fenced` 标记）在只读打开时不采信，
/// 首次读写打开时一次性把 `canceled` 迁回 `want_cancel`、`rejected` 删掉。
#[test]
fn upgrade_migration_converts_unverified_denials_once() {
    let root = std::env::temp_dir().join(format!(
        "aigit-up-upgrade-denials-{}-{}",
        std::process::id(),
        aigit_plugin_kit::now()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let up = root.join("upstream");
    std::fs::create_dir_all(&up).unwrap();

    {
        let db = rusqlite::Connection::open(up.join("state.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE want_cancel(request_id TEXT PRIMARY KEY);
             CREATE TABLE denials(request_id TEXT PRIMARY KEY, reason TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'rejected');
             CREATE TABLE mail(box_id TEXT NOT NULL DEFAULT '', id INTEGER NOT NULL,
                 state TEXT NOT NULL, claim TEXT NOT NULL DEFAULT '', result TEXT NOT NULL DEFAULT '',
                 updated INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(box_id, id));
             CREATE TABLE alarms(kind TEXT PRIMARY KEY, text TEXT NOT NULL, since INTEGER NOT NULL);
             INSERT INTO denials(request_id, reason, kind) VALUES('up/m1/1/land/v1', '', 'canceled');
             INSERT INTO denials(request_id, reason, kind) VALUES('up/m1/2/land/v2', 'old deny', 'rejected');",
        )
        .unwrap();
    }

    // 升级迁移尚未跑时只读打开：绝不采信旧 denials，同时把旧 canceled 视作 want_cancel。
    let ro = State::open_readonly(&root).unwrap().unwrap();
    assert!(ro.denial("up/m1/1/land/v1").unwrap().is_none());
    assert!(ro.denial("up/m1/2/land/v2").unwrap().is_none());
    assert!(ro.has_want_cancel("up/m1/1/land/v1").unwrap());
    assert!(!ro.has_want_cancel("up/m1/2/land/v2").unwrap());
    drop(ro);

    // 首次读写打开执行一次性迁移。
    let st = State::open(&root).unwrap();
    assert_eq!(
        st.meta(aigit_upstream::compat::DENIALS_FENCED_META_KEY)
            .unwrap()
            .as_deref(),
        Some("1")
    );
    assert!(st.has_want_cancel("up/m1/1/land/v1").unwrap());
    assert!(!st.has_want_cancel("up/m1/2/land/v2").unwrap());
    assert!(st.denial("up/m1/1/land/v1").unwrap().is_none());
    assert!(st.denial("up/m1/2/land/v2").unwrap().is_none());

    // 迁移完成后写入新的已核实 denials，再次打开绝不重复清理。
    st.record_settled(
        "up/m1/3/land/v3",
        None,
        Some(&Denial::Rejected("fenced".into())),
    )
    .unwrap();
    drop(st);

    let st2 = State::open(&root).unwrap();
    assert_eq!(
        st2.denial("up/m1/3/land/v3").unwrap(),
        Some(Denial::Rejected("fenced".into()))
    );
    drop(st2);
    let _ = std::fs::remove_dir_all(&root);
}

/// 升级迁移（服务器）：`server.db` 旧 `sessions.epoch` 迁成空 `session_id`，旧连接一律算过期。
#[test]
fn upgrade_migration_expires_legacy_sessions() {
    let root = std::env::temp_dir().join(format!(
        "aigit-up-upgrade-sess-{}-{}",
        std::process::id(),
        aigit_plugin_kit::now()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let up = root.join("upstream");
    std::fs::create_dir_all(&up).unwrap();

    {
        let db = rusqlite::Connection::open(up.join("server.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE rewound_tips(commit_sha TEXT PRIMARY KEY, dropped_at INTEGER NOT NULL);
             CREATE TABLE machines(machine_id TEXT PRIMARY KEY, site TEXT NOT NULL,
                 first_seen INTEGER NOT NULL, last_seen INTEGER NOT NULL, has_daemon INTEGER NOT NULL DEFAULT 1);
             CREATE TABLE machine_old_sites(machine_id TEXT NOT NULL, site TEXT NOT NULL, PRIMARY KEY(machine_id, site));
             CREATE TABLE sessions(machine_id TEXT PRIMARY KEY, epoch INTEGER NOT NULL, instance_id TEXT NOT NULL DEFAULT '');
             CREATE TABLE server_alarms(kind TEXT PRIMARY KEY, text TEXT NOT NULL, since INTEGER NOT NULL);
             INSERT INTO sessions(machine_id, epoch, instance_id) VALUES('m1', 7, 'inst-old');",
        )
        .unwrap();
    }

    let srv_ro = ServerState::open_readonly(&root).unwrap().unwrap();
    assert!(
        srv_ro.current_session("m1").unwrap().is_none(),
        "未迁移旧 server.db 的旧会话一律算过期"
    );
    drop(srv_ro);

    let srv = ServerState::open(&root).unwrap();
    assert!(
        srv.current_session("m1").unwrap().is_none(),
        "迁移后旧行 session_id 为空，旧连接算过期需重连"
    );
    assert_eq!(
        srv.current_session_instance("m1").unwrap().as_deref(),
        Some("inst-old"),
        "迁移时保留 instance_id"
    );
    let sid = srv.next_session("m1", "inst-new").unwrap();
    assert!(!sid.is_empty());
    assert_eq!(
        srv.current_session("m1").unwrap().as_deref(),
        Some(sid.as_str())
    );
    drop(srv);
    let _ = std::fs::remove_dir_all(&root);
}
