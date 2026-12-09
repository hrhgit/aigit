//! Section 3 (F-05) 主干防退回、`main_in` 错误分级与 `reset` 回归测试：
//! - 客户端只保留 `refs/aigit/upstream/main` 单引用，升级时自动清理旧 `refs/aigit/upstream/seen`；
//! - `carries_from` 遇对象缺失/git 错向上报错，不再吞成 `false`；
//! - `main_in` 的瞬时错误（`busy`/`main_moved`/`stale_session`/`aigit`）不记 `main_conflict`/`apart`，
//!   真分叉无 `paths` 时警报正文不出现字面 `null`；
//! - `reset` 对 `aigit.main` 去首尾空白，且按 `-z` 列工作树并跳过 `bare`/`prunable`。

mod common;

use aigit_plugin_kit::git::MAIN_REF;
use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::mainline;
use aigit_upstream::up::UPSTREAM_MAIN;
use common::World;
use serde_json::{Value, json};

struct FakeMainInLink {
    server_main: String,
    reply: Value,
}

impl Link for FakeMainInLink {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        match req["op"].as_str().unwrap_or("") {
            "main_in" => Ok(self.reply.clone()),
            other => panic!("unexpected op {other}: {req}"),
        }
    }
    fn pushes(&mut self) -> Vec<Value> {
        vec![]
    }
    fn push(&mut self, _refspecs: &[String]) -> LinkResult<()> {
        Ok(())
    }
    fn fetch(&mut self, _refspecs: &[String]) -> LinkResult<()> {
        let _ = &self.server_main;
        Ok(())
    }
}

#[test]
fn single_ref_cleans_legacy_seen_and_propagates_carries_from_errors() {
    let w = World::new("wire-ml-single-ref");
    let a = w.machine("alpha");
    w.sync(&a);

    // 1. 正常同步后只有 refs/aigit/upstream/main，不再创建 refs/aigit/upstream/seen。
    let m = w.open_machine(&a);
    assert!(m.run.rev(UPSTREAM_MAIN).unwrap().is_some());
    assert!(
        m.run.rev("refs/aigit/upstream/seen").unwrap().is_none(),
        "客户端只应保留单个引用 refs/aigit/upstream/main，不应再建 seen 引用"
    );

    // 2. 模拟升级前残留的 refs/aigit/upstream/seen：下次同步应在一处清掉。
    let cur = m.run.rev(UPSTREAM_MAIN).unwrap().unwrap();
    w.git(&a.repo, &["update-ref", "refs/aigit/upstream/seen", &cur]);
    w.sync(&a);
    assert!(
        m.run.rev("refs/aigit/upstream/seen").unwrap().is_none(),
        "升级同步后应清掉旧的 refs/aigit/upstream/seen"
    );

    // 3. carries_from 遇无效提交对象（退出码 128）必须返回 Err，不得吞成 Ok(false)。
    let res = mainline::carries_from(
        &m.run,
        "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
        &cur,
        &cur,
    );
    assert!(
        res.is_err(),
        "carries_from 查不存在对象应报 git 错，不得吞成 Ok(false)：{res:?}"
    );
}

#[test]
fn main_in_transient_errors_never_alarm_and_divergence_omits_null_paths() {
    let w = World::new("wire-ml-mainin-err");
    let a = w.machine("alpha");
    w.sync(&a);
    let srv_main = w.main_of(&w.server);

    // 在 alpha main 分支做一个本地提交，确保 up::main 会发 main_in。
    std::fs::write(a.repo.join("local.txt"), "local\n").unwrap();
    w.git(&a.repo, &["add", "local.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "local"]);
    w.ok(&a.repo, &["status"]);

    let mut m = w.open_machine(&a);
    m.server_main = Some(srv_main.clone());

    // 1. 一时的错误（busy / main_moved / stale_session / aigit）不记警报。
    for code in ["busy", "main_moved", "stale_session", "aigit"] {
        let mut link = FakeMainInLink {
            server_main: srv_main.clone(),
            reply: json!({"ok": false, "error": code, "message": format!("transient {code}"), "data": null}),
        };
        aigit_upstream::up::main(&mut m, &mut link).unwrap();
        let alarms = m.state.alarms().unwrap();
        assert!(
            alarms.is_empty(),
            "瞬时错误 {code} 不得记成 main_conflict 或其他警报：{alarms:?}"
        );
    }

    // 2. 真分叉（conflict）且 data.paths 缺失/null 时，记 main_conflict，正文不含字面 "null"。
    let mut link_no_paths = FakeMainInLink {
        server_main: srv_main.clone(),
        reply: json!({"ok": false, "error": "conflict", "message": "主干冲突", "data": null}),
    };
    aigit_upstream::up::main(&mut m, &mut link_no_paths).unwrap();
    let alarms = m.state.alarms().unwrap();
    let (_, text, _) = alarms
        .iter()
        .find(|(k, _, _)| k == "main_conflict")
        .unwrap_or_else(|| panic!("conflict 应记 main_conflict：{alarms:?}"));
    assert!(
        !text.contains("null"),
        "无 paths 时警报正文不得出现字面 null：{text}"
    );

    // 3. 真分叉且带 paths 数组时，正文列出路径。
    m.state.clear_alarm("main_conflict").unwrap();
    let mut link_paths = FakeMainInLink {
        server_main: srv_main,
        reply: json!({"ok": false, "error": "conflict", "message": "主干冲突", "data": {"paths": ["a.txt", "b.txt"]}}),
    };
    aigit_upstream::up::main(&mut m, &mut link_paths).unwrap();
    let alarms2 = m.state.alarms().unwrap();
    let (_, text2, _) = alarms2
        .iter()
        .find(|(k, _, _)| k == "main_conflict")
        .unwrap();
    assert!(
        text2.contains("a.txt") && text2.contains("b.txt"),
        "带 paths 时警报正文应包含路径：{text2}"
    );
}

#[test]
fn reset_trims_aigit_main_and_skips_prunable_worktree() {
    let w = World::new("wire-ml-reset");
    let a = w.machine("alpha");
    w.sync(&a);
    let srv_main = w.main_of(&w.server);

    // 制造一个已删目录的 prunable 工作树，并把 aigit.main 设成带首尾空白的 "  main  "。
    let gone_wt = w.root.join("alpha-prunable");
    w.git(
        &a.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "tmp-gone",
            gone_wt.to_str().unwrap(),
        ],
    );
    std::fs::remove_dir_all(&gone_wt).unwrap();

    // 在 alpha 主工作目录（检出 main）上做一个本地提交，再设带空格的 aigit.main。
    std::fs::write(a.repo.join("dirty_main.txt"), "x\n").unwrap();
    w.git(&a.repo, &["add", "dirty_main.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "ahead"]);
    let ahead = w.git(&a.repo, &["rev-parse", "HEAD"]);
    w.git(&a.repo, &["update-ref", MAIN_REF, &ahead]);
    w.git(&a.repo, &["config", "aigit.main", "  main  "]);

    let r = w.aigit(&a.repo, &["upstream", "reset", "--json"]);
    assert_eq!(r.code, 0, "reset 应去空白并成功：{} {}", r.out, r.err);
    assert_eq!(r.json["branch"], "main", "{}", r.out);
    assert_eq!(w.git(&a.repo, &["rev-parse", "HEAD"]), srv_main);
    assert_eq!(w.main_of(&a.repo), srv_main);
}

#[test]
fn main_in_reaction_classifies_offline_timeout_unrelated_and_keeps_single_divergence() {
    let w = World::new("wire-ml-reaction");
    let a = w.machine("alpha");
    w.sync(&a);
    let srv_main = w.main_of(&w.server);

    std::fs::write(a.repo.join("local.txt"), "local\n").unwrap();
    w.git(&a.repo, &["add", "local.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "local"]);
    w.ok(&a.repo, &["status"]);

    let mut m = w.open_machine(&a);
    m.server_main = Some(srv_main.clone());

    // offline 与 timeout 都应中止本轮，按掉线报错返回，不再被吞成 Ok。
    for code in ["offline", "timeout"] {
        let mut link = FakeMainInLink {
            server_main: srv_main.clone(),
            reply: json!({"ok": false, "error": code, "message": format!("link {code}"), "data": null}),
        };
        let err = aigit_upstream::up::main(&mut m, &mut link)
            .expect_err(&format!("{code} 必须中止本轮并返回错误"));
        assert_eq!(err.code, code, "{err:?}");
        assert!(
            m.state.alarms().unwrap().is_empty(),
            "掉线由外层记 offline_since"
        );
    }

    // unrelated 归入分叉，记 main_conflict。
    let mut link_unrelated = FakeMainInLink {
        server_main: srv_main.clone(),
        reply: json!({"ok": false, "error": "unrelated", "message": "没有共同的历史", "data": null}),
    };
    aigit_upstream::up::main(&mut m, &mut link_unrelated).unwrap();
    let kinds: Vec<String> = m
        .state
        .alarms()
        .unwrap()
        .into_iter()
        .map(|(k, _, _)| k)
        .collect();
    assert_eq!(kinds, vec!["main_conflict"]);

    // 再收到 rewound 时，必须顶掉 main_conflict，客户端同一时间最多一条分叉警报。
    let mut link_rewound = FakeMainInLink {
        server_main: srv_main.clone(),
        reply: json!({"ok": false, "error": "rewound", "message": "服务器已退回", "data": null}),
    };
    aigit_upstream::up::main(&mut m, &mut link_rewound).unwrap();
    let kinds: Vec<String> = m
        .state
        .alarms()
        .unwrap()
        .into_iter()
        .map(|(k, _, _)| k)
        .collect();
    assert_eq!(kinds, vec!["rewound"], "分叉警报只能保留一格：{kinds:?}");
}

#[test]
fn foreground_and_daemon_record_same_sync_alarm_on_server_rejection() {
    let w = World::new("wire-ml-fg-daemon-sync");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    let a = w.machine("alpha");
    w.sync(&a);

    // 服务器临时关掉 landHere -> 前台同步失败并把服务器错码和原话记进 sync 警报。
    w.git(&w.server, &["config", "--local", "aigit.landHere", "false"]);
    let fg = w.aigit(&a.repo, &["upstream", "--json"]);
    assert_ne!(fg.code, 0, "{}", fg.out);
    assert_eq!(fg.json["error"], "lands_here_disabled", "{}", fg.out);

    let st_fg = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    let alarms_fg = st_fg["alarms"].as_array().unwrap();
    assert!(
        alarms_fg.iter().all(|x| x["kind"] != "lands_here_disabled"),
        "客户端 state.db 不再落盘 lands_here_disabled：{st_fg}"
    );
    let sync_fg = alarms_fg
        .iter()
        .find(|x| x["kind"] == "sync")
        .unwrap_or_else(|| panic!("前台失败也应记 sync 警报：{st_fg}"));
    let text_fg = sync_fg["text"].as_str().unwrap_or("");
    assert!(
        text_fg.contains("lands_here_disabled") && text_fg.contains("aigit.landHere"),
        "sync 警报话里应带上服务器码和原话：{sync_fg}"
    );

    // 清掉警报再起常驻守护，确认常驻也记同一条 sync 警报（不再记 lands_here_disabled）。
    let db = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    db.clear_alarm("sync").unwrap();
    drop(db);
    assert_eq!(w.aigit(&a.repo, &["upstream", "start"]).code, 0);
    let _stop = defer_stop(&w, &a.repo);
    aigit_plugin_kit::testing::wait_until("常驻记下 sync 警报", common::WAIT_LIMIT, || {
        let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
        st["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == "sync"))
    });
    let st_d = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    let alarms_d = st_d["alarms"].as_array().unwrap();
    assert!(
        alarms_d.iter().all(|x| x["kind"] != "lands_here_disabled"),
        "常驻也不应再落盘 lands_here_disabled：{st_d}"
    );
    let text_d = alarms_d.iter().find(|x| x["kind"] == "sync").unwrap()["text"]
        .as_str()
        .unwrap();
    assert_eq!(text_d, text_fg, "前台和常驻记警报的方式应完全一致");

    // 恢复服务器配置后，同步成功自动清掉 sync 警报。
    w.git(
        &w.server,
        &["config", "--local", "--unset", "aigit.landHere"],
    );
    aigit_plugin_kit::testing::wait_until(
        "恢复后 sync 警报清除",
        common::WAIT_LIMIT,
        || w.aigit(&a.repo, &["upstream", "status", "--json"]).json["alarms"] == json!([]),
    );
}

struct StopDaemon<'a> {
    w: &'a World,
    repo: std::path::PathBuf,
}

impl Drop for StopDaemon<'_> {
    fn drop(&mut self) {
        let _ = self.w.aigit(&self.repo, &["upstream", "stop"]);
    }
}

fn defer_stop<'a>(w: &'a World, repo: &std::path::Path) -> StopDaemon<'a> {
    StopDaemon {
        w,
        repo: repo.to_path_buf(),
    }
}

#[test]
fn legacy_client_alarms_migrate_apart_and_drop_server_role_rows_on_open() {
    let w = World::new("wire-ml-legacy-alarms");
    let a = w.machine("alpha");
    w.sync(&a);
    let data = a.repo.join(".git/aigit");
    let db_path = data.join("upstream/state.db");

    // 1. 旧库含 apart、lands_here_disabled、role_conflict -> 开库后 apart 改名 main_conflict，另两条删除。
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO alarms(kind, text, since) VALUES('apart', 'old apart', 100)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO alarms(kind, text, since) VALUES('lands_here_disabled', 'old lh', 101)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO alarms(kind, text, since) VALUES('role_conflict', 'old rc', 102)",
            [],
        )
        .unwrap();
    }
    let st = aigit_upstream::local::State::open(&data).unwrap();
    let alarms = st.alarms().unwrap();
    assert_eq!(alarms.len(), 1, "{alarms:?}");
    assert_eq!(alarms[0].0, "main_conflict");
    assert_eq!(alarms[0].1, "old apart");
    assert_eq!(alarms[0].2, 100);
    drop(st);

    // 2. 旧库同时有 apart 和 main_conflict -> 删掉 apart，保留原 main_conflict。
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO alarms(kind, text, since) VALUES('apart', 'dup apart', 200)",
            [],
        )
        .unwrap();
    }
    let st2 = aigit_upstream::local::State::open(&data).unwrap();
    let alarms2 = st2.alarms().unwrap();
    assert_eq!(alarms2.len(), 1, "{alarms2:?}");
    assert_eq!(alarms2[0].0, "main_conflict");
    assert_eq!(alarms2[0].1, "old apart");
}

#[test]
fn follow_main_clears_main_conflict_once_local_is_ancestor_of_server() {
    let w = World::new("wire-ml-follow-clear");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    w.sync(&a);

    // beta 推一版让服务器主干前进到 s1（alpha 仍停在 s0，是 s1 的祖先）。
    w.edit(&b, "f0.txt", 1, "beta-ahead");
    w.ok(&b.wt, &["land", "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);
    w.server_queue_run();
    let s1 = w.main_of(&w.server);

    // 模拟 alpha 此前曾有 main_conflict 警报（且本机已对齐到 s0，现在是服务器 s1 的祖先）。
    let mut m = w.open_machine(&a);
    m.state
        .alarm("main_conflict", "之前的分叉", aigit_plugin_kit::now())
        .unwrap();
    m.server_main = Some(s1.clone());
    let mut srv_run = aigit_upstream::run::Runner::new(&w.server);
    srv_run.envs = w.env.clone();
    srv_run.exe = Some(common::aigit_bin().into());
    let server = aigit_upstream::server::Server::open_with(&w.server, srv_run).unwrap();
    let mut link = FollowOnlyLink {
        server,
        conn: aigit_upstream::server::ConnSession::default(),
        local_run: m.run.clone(),
        server_dir: w.server.clone(),
    };
    let moved = aigit_upstream::down::follow_main(&mut m, &mut link).unwrap();
    assert!(moved, "应跟上服务器主干");
    assert_eq!(w.main_of(&a.repo), s1);
    assert!(
        m.state.alarms().unwrap().is_empty(),
        "跟上服务器主干后 main_conflict 必须清除：{:?}",
        m.state.alarms().unwrap()
    );
}

struct FollowOnlyLink {
    server: aigit_upstream::server::Server,
    conn: aigit_upstream::server::ConnSession,
    local_run: aigit_upstream::run::Runner,
    server_dir: std::path::PathBuf,
}

impl Link for FollowOnlyLink {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        Ok(self.server.handle_in_session(&mut self.conn, &req))
    }
    fn pushes(&mut self) -> Vec<Value> {
        vec![]
    }
    fn push(&mut self, _refspecs: &[String]) -> LinkResult<()> {
        Ok(())
    }
    fn fetch(&mut self, refspecs: &[String]) -> LinkResult<()> {
        let mut args = vec!["fetch", "-q", "--no-tags"];
        let srv = self.server_dir.to_string_lossy().into_owned();
        args.push(&srv);
        for r in refspecs {
            args.push(r.as_str());
        }
        self.local_run.git_ok(&args).unwrap();
        Ok(())
    }
}

#[test]
fn enqueue_timeout_stops_pass_as_offline_instead_of_transient() {
    let w = World::new("wire-ml-enq-timeout");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "timeout-test");
    w.sync(&a);
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);

    let mut m = w.open_machine(&a);
    let mut srv_run = aigit_upstream::run::Runner::new(&w.server);
    srv_run.envs = w.env.clone();
    srv_run.exe = Some(common::aigit_bin().into());
    let server = aigit_upstream::server::Server::open_with(&w.server, srv_run).unwrap();
    let mut link = EnqueueTimeoutLink {
        server,
        conn: aigit_upstream::server::ConnSession::default(),
    };
    let err = m
        .pass(&mut link)
        .expect_err("enqueue 返回 timeout 必须按掉线中止本轮，不得按瞬时错吞掉");
    assert_eq!(err.code, "timeout", "{err:?}");
}

struct EnqueueTimeoutLink {
    server: aigit_upstream::server::Server,
    conn: aigit_upstream::server::ConnSession,
}

impl Link for EnqueueTimeoutLink {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        if req["op"] == "enqueue" {
            return Ok(json!({"ok": false, "error": "timeout", "message": "wait timed out"}));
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
