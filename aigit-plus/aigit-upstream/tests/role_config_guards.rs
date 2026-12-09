//! 一、角色与配置统一口径回归测试（F-02）：
//! - `alarmAfter` 只解析一次，拒绝负数、非数字、`inf`、`NaN`（报 `config` 不 panic），小数秒不截断；
//! - 致命角色冲突（未知 `role`、`server` 同配 `remote`）在全部入口统一报 `role_conflict`；
//! - 长连接里改角色后守护进程下一次重读配置即退出；
//! - `at` 在非服务器仓不建 `mail.db` 并报 `role_conflict`，残留服务器库只报警告不翻转角色。

mod common;

use aigit_plugin_kit::git::Git;
use aigit_upstream::server::{ConnSession, Server};
use common::{World, wait_for_ok};
use serde_json::json;

struct StopDaemon<'a>(&'a World, std::path::PathBuf);
impl Drop for StopDaemon<'_> {
    fn drop(&mut self) {
        let _ = self.0.aigit(&self.1, &["upstream", "stop"]);
    }
}

#[test]
fn alarm_after_rejects_invalid_values_everywhere_and_preserves_fractional_duration() {
    let w = World::new("f02-alarm-after");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "hi");
    w.sync(&a);
    let ca = w.change(&a);

    // 1. 负数、非数字、inf、NaN 在 status、machine ls、前台同步里都报 config 错且绝不 panic。
    for bad in ["-1", "abc", "inf", "-inf", "NaN"] {
        w.git(&a.repo, &["config", "aigit-upstream.alarmAfter", bad]);
        let st = w.aigit(&a.repo, &["upstream", "status", "--json"]);
        assert_ne!(st.code, 0, "alarmAfter={bad} 时 status 应报错：{}", st.out);
        assert_eq!(st.json["error"], "config", "alarmAfter={bad}: {}", st.out);

        let sync = w.aigit(&a.repo, &["upstream", "--json"]);
        assert_ne!(sync.code, 0, "alarmAfter={bad} 时同步应报错：{}", sync.out);
        assert_eq!(
            sync.json["error"], "config",
            "alarmAfter={bad}: {}",
            sync.out
        );

        w.git(&w.server, &["config", "aigit-upstream.alarmAfter", bad]);
        let srv_st = w.aigit(&w.server, &["upstream", "status", "--json"]);
        assert_ne!(
            srv_st.code, 0,
            "alarmAfter={bad} 时服务器 status 应报错：{}",
            srv_st.out
        );
        assert_eq!(
            srv_st.json["error"], "config",
            "alarmAfter={bad}: {}",
            srv_st.out
        );

        let mls = w.aigit(&w.server, &["upstream", "machine", "ls", "--json"]);
        assert_ne!(
            mls.code, 0,
            "alarmAfter={bad} 时 machine ls 应报错：{}",
            mls.out
        );
        assert_eq!(mls.json["error"], "config", "alarmAfter={bad}: {}", mls.out);
    }

    // 2. 小数秒 0.5 全程保持 Duration，不得截断为 0（刚放的新信和刚同步的机器不得立刻报警）。
    // 把 created / last_seen 设到将来 60 秒，避免查询时跨挂钟整秒边界导致 waited=1 > 0.5（规则 3）。
    w.git(&w.server, &["config", "aigit-upstream.alarmAfter", "0.5"]);
    let put = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "count", "frac"],
    );
    assert_eq!(put.code, 0, "{} {}", put.out, put.err);
    let future = aigit_plugin_kit::now() + 60;
    {
        let conn = rusqlite::Connection::open(w.server.join("aigit/upstream/mail.db")).unwrap();
        conn.execute("UPDATE mail SET created=?1", [future])
            .unwrap();
        let sconn = rusqlite::Connection::open(w.server.join("aigit/upstream/server.db")).unwrap();
        sconn
            .execute("UPDATE machines SET last_seen=?1", [future])
            .unwrap();
    }
    let srv_st = w.aigit(&w.server, &["upstream", "status", "--json"]);
    assert_eq!(srv_st.code, 0, "{} {}", srv_st.out, srv_st.err);
    let alarms = srv_st.json["alarms"].as_array().unwrap();
    assert!(
        !alarms.iter().any(|x| x["kind"]
            .as_str()
            .is_some_and(|k| k.starts_with("mail:stale:") || k.starts_with("machine_offline:"))),
        "alarmAfter=0.5 且 waited=0 时不得把 0.5 截断成 0 立刻报警：{srv_st:?}"
    );
    let mls = w.aigit(&w.server, &["upstream", "machine", "ls", "--json"]);
    assert_eq!(mls.code, 0, "{} {}", mls.out, mls.err);
    assert_eq!(
        mls.json["machines"][0]["offline"], false,
        "alarmAfter=0.5 且 waited=0 时机器不得立刻判掉线：{}",
        mls.out
    );
}

#[test]
fn fatal_role_conflicts_rejected_uniformly_across_all_entrypoints() {
    let w = World::new("f02-role-all");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "v1");
    w.sync(&a);
    let ca = w.change(&a);
    let main_sha = w.main_of(&a.repo);

    // 分别测两种致命冲突：(1) role 值不认识；(2) role = server 同时配了 remote。
    for (label, role_val) in [("unknown-role", "bogus"), ("server-with-remote", "server")] {
        w.git(&a.repo, &["config", "aigit-upstream.role", role_val]);
        w.git(&a.repo, &["config", "aigit-upstream.remote", "origin"]);
        let git = Git::discover(&a.repo, false).unwrap();

        // 1. 服务器侧入口：hello、main_in、转发写请求、信箱 RPC。
        let srv = Server::open_with(&a.repo, w.runner(&git.common_dir)).unwrap();
        let mut conn = ConnSession::default();
        for req in [
            json!({"op": "hello", "machine": "m-other", "since": null, "site": "h:/x"}),
            json!({"op": "main_in", "commit": main_sha, "machine": "m-other"}),
            json!({"op": "publish", "change": ca, "commit": main_sha}),
            json!({"op": "enqueue", "change": ca, "version": main_sha}),
            json!({"op": "cancel", "entry": 1}),
            json!({"op": "mail", "machine": "m-other"}),
            json!({"op": "mail_take", "mail": 1, "claim": "c1"}),
            json!({"op": "mail_done", "mail": 1, "state": "done", "result": "ok"}),
        ] {
            let ans = srv.handle_in_session(&mut conn, &req);
            assert_eq!(
                ans["ok"], false,
                "[{label}] Server::handle({}) 应拒绝：{ans}",
                req["op"]
            );
            assert_eq!(
                ans["error"], "role_conflict",
                "[{label}] Server::handle({}) 应报 role_conflict：{ans}",
                req["op"]
            );
        }

        // 2. 落地 hook 与取消 hook。
        let land_in = json!({
            "stage": "land",
            "entry": 1,
            "change": {"id": ca},
            "version": main_sha,
        });
        let land_err = aigit_upstream::land::pre_land(&git, &land_in).unwrap_err();
        assert_eq!(
            land_err.code, "role_conflict",
            "[{label}] pre-land(land): {land_err:?}"
        );
        let cancel_in = json!({
            "stage": "cancel",
            "entry": 1,
            "change": ca,
            "version": main_sha,
        });
        let cancel_err = aigit_upstream::land::pre_land(&git, &cancel_in).unwrap_err();
        assert_eq!(
            cancel_err.code, "role_conflict",
            "[{label}] pre-land(cancel): {cancel_err:?}"
        );

        // 3. daemon start / once / ensure。
        assert_eq!(
            aigit_upstream::daemon::start(&git).unwrap_err().code,
            "role_conflict",
            "[{label}] daemon::start"
        );
        assert_eq!(
            aigit_upstream::daemon::once(&git).unwrap_err().code,
            "role_conflict",
            "[{label}] daemon::once"
        );
        assert_eq!(
            aigit_upstream::daemon::ensure(&git).unwrap_err().code,
            "role_conflict",
            "[{label}] daemon::ensure"
        );

        // 4. CLI 入口：reset、at、status、dismiss。
        for args in [
            vec!["upstream", "reset", "--json"],
            vec!["upstream", "at", &ca, "--json", "--", "status"],
            vec!["upstream", "status", "--json"],
            vec!["upstream", "dismiss", "--all", "--json"],
        ] {
            let r = w.aigit(&a.repo, &args);
            assert_ne!(r.code, 0, "[{label}] {args:?} 应拒绝：{}", r.out);
            assert_eq!(
                r.json["error"], "role_conflict",
                "[{label}] {args:?} 应报 role_conflict：{}",
                r.out
            );
        }
    }
}

#[test]
fn daemon_exits_when_role_changed_during_long_connection() {
    let w = World::new("f02-watch-role-exit");
    let a = w.machine("alpha");
    w.git(&a.repo, &["config", "aigit-upstream.interval", "0.2"]);
    let start = w.aigit(&a.repo, &["upstream", "start", "--json"]);
    assert_eq!(start.code, 0, "{} {}", start.out, start.err);
    let _guard = StopDaemon(&w, a.repo.clone());
    let git = Git::discover(&a.repo, false).unwrap();
    wait_for_ok(
        "守护持锁运行中",
        || match aigit_upstream::daemon::running(&git).unwrap() {
            Some(_) => Ok(()),
            None => Err("daemon::running() == None"),
        },
    );

    // 长连接运行中把角色改错：下一次重读配置（约 1 秒内）守护必须自行退出。
    w.git(&a.repo, &["config", "aigit-upstream.role", "bogus"]);
    wait_for_ok(
        "角色改错后守护退出",
        || match aigit_upstream::daemon::running(&git).unwrap() {
            None => Ok(()),
            Some(pid) => Err(format!("daemon still running pid={pid}")),
        },
    );
}

#[test]
fn at_never_creates_mail_db_on_non_server_and_server_files_only_warn() {
    let w = World::new("f02-at-no-flip");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    w.edit(&a, "f0.txt", 1, "from-a");
    let ca = w.change(&a);
    w.sync(&a);
    w.sync(&b);

    // 1. 在客户端仓 beta 上对远端改动 ca 跑 `at`：必须报 role_conflict 且不建 mail.db。
    let cli_at = w.aigit(&b.repo, &["upstream", "at", &ca, "--json", "--", "status"]);
    assert_ne!(cli_at.code, 0, "客户端跑远端 at 应拒绝：{}", cli_at.out);
    assert_eq!(cli_at.json["error"], "role_conflict", "{}", cli_at.out);
    assert!(
        !b.repo.join(".git/aigit/upstream/mail.db").exists(),
        "客户端跑远端 at 绝不能建 mail.db"
    );

    // 2. 在单机仓（无 role、无 remote、无 server.db/mail.db）对远端改动跑 `at`：报 role_conflict 且不建 mail.db、不翻成 server。
    let solo = w.root.join("solo");
    w.git(
        &w.root,
        &["clone", "-q", w.server.to_str().unwrap(), "solo"],
    );
    w.ok(&solo, &["init"]);
    let main = w.main_of(&solo);
    let tree = w.git(&solo, &["rev-parse", &format!("{main}^{{tree}}")]);
    let far = "0123456789abcdef0123456789abcdef";
    let msg = format!("far\n\nAigit-Change: {far}\n");
    let commit = w.git(&solo, &["commit-tree", &tree, "-p", &main, "-m", &msg]);
    let pub_req = json!({
        "op": "publish",
        "change": far,
        "commit": commit,
        "dir": {"machine": "other-m", "path": "/far/wt", "git_dir": "worktrees/w1", "id": "r1"},
    })
    .to_string();
    assert_eq!(w.aigit_in(&solo, &["request"], Some(&pub_req)).code, 0);

    let solo_at = w.aigit(&solo, &["upstream", "at", far, "--json", "--", "status"]);
    assert_ne!(solo_at.code, 0, "单机仓跑远端 at 应拒绝：{}", solo_at.out);
    assert_eq!(solo_at.json["error"], "role_conflict", "{}", solo_at.out);
    assert!(
        !solo.join(".git/aigit/upstream/mail.db").exists(),
        "单机仓跑远端 at 绝不能建 mail.db"
    );
    let solo_st = w.aigit(&solo, &["upstream", "status", "--json"]).json;
    assert_eq!(
        solo_st["role"], "none",
        "单机仓跑完被拒的 at 后角色仍应是 none：{solo_st}"
    );

    // 3. 文件在、配置不对的：客户端仓里放一个 server.db，角色仍按配置是 client，并在 warnings 报警告。
    std::fs::write(b.repo.join(".git/aigit/upstream/server.db"), b"").unwrap();
    let b_st = w.aigit(&b.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(
        b_st["role"], "client",
        "有 server.db 时客户端角色不得被文件翻转：{b_st}"
    );
    assert!(
        b_st["warnings"].as_array().is_some_and(|ws| !ws.is_empty()),
        "客户端仓存在残留 server.db 应报警告：{b_st}"
    );

    // 4. 旧版服务器（无 role 配置但已有 server.db）：兼容识别为 server，但同样在 warnings 提示补写角色。
    let srv_st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert_eq!(srv_st["role"], "server", "{srv_st}");
    assert!(
        srv_st["warnings"]
            .as_array()
            .is_some_and(|ws| !ws.is_empty()),
        "未配 role 但靠 server.db 兼容推导时应报警告：{srv_st}"
    );
}
