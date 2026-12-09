//! 一、角色与配置统一口径回归测试（F-02）：
//! - `alarmAfter` 只解析一次，拒绝负数、非数字、`inf`、`NaN`（报 `config` 不 panic），小数秒不截断；
//! - 致命角色冲突（未知 `role`、`server` 同配 `remote`）在全部入口统一报 `role_conflict`；
//! - 长连接里改角色后守护进程下一次重读配置即退出；
//! - `at` 在非服务器仓不建 `mail.db` 并报 `role_conflict`，残留服务器库只报警告不翻转角色。

mod common;

use aigit_plugin_kit::git::Git;
use aigit_upstream::config::Config;
use aigit_upstream::role::{self, Need, Role};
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

        // 1. 服务器侧入口：info、hello、main_in、转发写请求、信箱 RPC，以及全部 8 个只读转发 RPC。
        let srv = Server::open_with(&a.repo, w.runner(&git.common_dir)).unwrap();
        let mut conn = ConnSession::default();
        for req in [
            json!({"op": "info"}),
            json!({"op": "hello", "machine": "m-other", "since": null, "site": "h:/x"}),
            json!({"op": "main_in", "commit": main_sha, "machine": "m-other"}),
            json!({"op": "publish", "change": ca, "commit": main_sha}),
            json!({"op": "enqueue", "change": ca, "version": main_sha}),
            json!({"op": "cancel", "entry": 1}),
            json!({"op": "mail", "machine": "m-other"}),
            json!({"op": "mail_take", "mail": 1, "claim": "c1"}),
            json!({"op": "mail_done", "mail": 1, "state": "done", "result": "ok"}),
            json!({"op": "entry", "entry": 1}),
            json!({"op": "show", "id": ca}),
            json!({"op": "latest", "open": true}),
            json!({"op": "events", "since": 0, "limit": 10}),
            json!({"op": "main"}),
            json!({"op": "queue", "all": false}),
            json!({"op": "changes", "all": false}),
            json!({"op": "status", "change": ca}),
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

#[test]
fn server_only_rejects_every_fatal_server_conflict_regardless_of_order() {
    let w = World::new("role-server-only-all");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    // 同时设 aigit.landHere=false 与客户端钩子 aigit.preLand=upstream：
    // conflicts[0] 为 lands_here_disabled、conflicts[1] 为 role_conflict，
    // Need::ServerOnly 必须和 Need::ServerRpc 一样拒绝，不得因只看 conflicts.first() 而放行。
    w.git(&w.server, &["config", "--local", "aigit.landHere", "false"]);
    w.git(
        &w.server,
        &["config", "--local", "aigit.preLand", "upstream"],
    );

    let git = Git::discover(&w.server, false).unwrap();
    let cfg = Config::load(&git).unwrap();
    assert_eq!(cfg.role.role, Role::Server);
    let rpc_err = role::check(&cfg, Need::ServerRpc).unwrap_err();
    let only_err = role::check(&cfg, Need::ServerOnly).unwrap_err();
    assert_eq!(
        only_err.code, rpc_err.code,
        "ServerOnly 与 ServerRpc 对同一组服务器致命冲突应采用同一判定：only={only_err:?} rpc={rpc_err:?}"
    );

    // 仅设 aigit.landHere=false（不留客户端钩子）时同样拒绝。
    w.git(
        &w.server,
        &["config", "--local", "--unset-all", "aigit.preLand"],
    );
    let cfg_land = Config::load(&git).unwrap();
    let rpc_err2 = role::check(&cfg_land, Need::ServerRpc).unwrap_err();
    let only_err2 = role::check(&cfg_land, Need::ServerOnly).unwrap_err();
    assert_eq!(only_err2.code, "lands_here_disabled");
    assert_eq!(only_err2.code, rpc_err2.code);
}

#[test]
fn config_load_and_server_requests_reuse_cached_config_until_files_change() {
    let w = World::new("cfg-watch-count");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    let a = w.machine("alpha");
    w.sync(&a);

    let git_log = w.root.join("git-config.log");
    let bin = w.root.join("wrap-git");
    std::fs::create_dir_all(&bin).unwrap();
    let real_git = aigit_plugin_kit::platform::on_path("git").unwrap();
    common::write_exec(
        bin.join("git"),
        &format!(
            "#!/bin/sh\nif [ \"$1\" = \"-c\" ]; then shift 2; fi\nif [ \"$1\" = \"config\" ]; then printf '%s\\n' \"$*\" >> '{}'; fi\nexec '{}' \"$@\"\n",
            git_log.display(),
            real_git.display(),
        ),
    );
    let base_path = w
        .env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let wrapped_path = format!("{}:{base_path}", bin.display());

    // 1. 客户端设了 aigit.landHere = false 时，一次 `aigit upstream status --json` 中 Config::load 只应起 1 次 git config。
    let st = w
        .cmd(std::path::Path::new(common::UPSTREAM), &a.repo)
        .env("PATH", &wrapped_path)
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(
        st.status.success(),
        "{}",
        String::from_utf8_lossy(&st.stderr)
    );
    let client_cfg_calls: Vec<String> = std::fs::read_to_string(&git_log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("--get-regexp") || l.contains("--type=bool"))
        .map(String::from)
        .collect();
    assert_eq!(
        client_cfg_calls.len(),
        1,
        "Config::load 设了 aigit.landHere 时只应起 1 次 git config，不再另起 --type=bool：{client_cfg_calls:?}"
    );

    // 2. 服务器连着处理多条 hello / mail / 写请求，配置未变只应读一次；修改 config 后立刻重读并拒绝。
    let _ = std::fs::write(&git_log, "");
    let mut cmd = w.cmd(std::path::Path::new(common::UPSTREAM), &w.server);
    cmd.env("PATH", &wrapped_path)
        .args(["serve", w.server.to_str().unwrap()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut call_id = 1i64;
    let mut rpc = |mut req: serde_json::Value| -> serde_json::Value {
        use std::io::{BufRead, Write};
        let id = call_id;
        call_id += 1;
        req["call"] = json!(id);
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        loop {
            line.clear();
            assert!(stdout.read_line(&mut line).unwrap() > 0, "serve exited");
            let v: serde_json::Value = serde_json::from_str(&line).unwrap();
            if v.get("push").is_none() {
                assert_eq!(v["re"], json!(id), "{v}");
                return v;
            }
        }
    };

    for _ in 0..4 {
        let h = rpc(
            json!({"op": "hello", "machine": "m-cfg", "since": null, "site": "h:/cfg", "instance": "i-cfg"}),
        );
        assert_eq!(h["ok"], true, "{h}");
        let m = rpc(json!({"op": "mail", "machine": "m-cfg"}));
        assert_eq!(m["ok"], true, "{m}");
        let ca = rpc(json!({"op": "client_alarms", "machine": "m-cfg", "client_alarms": []}));
        assert_eq!(ca["ok"], true, "{ca}");
    }
    let srv_cfg_calls: Vec<String> = std::fs::read_to_string(&git_log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("--get-regexp") || l.contains("--type=bool"))
        .map(String::from)
        .collect();
    assert_eq!(
        srv_cfg_calls.len(),
        1,
        "服务器 12 条请求期间配置未变只应读 1 次 git config：{srv_cfg_calls:?}"
    );

    // 改服务器配置为 aigit.landHere = false，下一条请求立刻重读并拒收。
    w.git(&w.server, &["config", "--local", "aigit.landHere", "false"]);
    let blocked = rpc(json!({"op": "client_alarms", "machine": "m-cfg", "client_alarms": []}));
    assert_eq!(blocked["ok"], false, "{blocked}");
    assert_eq!(blocked["error"], "lands_here_disabled", "{blocked}");

    drop(stdin);
    let _ = child.wait();

    // 3. 空闲守护跨越多次每秒热检周期（3.5s），配置未变只应在启动时读 1 次，不再每秒起 git config。
    w.git(
        &w.server,
        &["config", "--local", "--unset-all", "aigit.landHere"],
    );
    let _ = std::fs::write(&git_log, "");
    let mut daemon = w
        .cmd(std::path::Path::new(common::UPSTREAM), &a.repo)
        .env("PATH", &wrapped_path)
        .args(["_daemon"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let git_a = Git::discover(&a.repo, false).unwrap();
    wait_for_ok(
        "守护持锁运行中",
        || match aigit_upstream::daemon::running(&git_a).unwrap() {
            Some(pid) if pid != 0 => Ok(()),
            other => Err(format!("daemon::running() = {other:?}")),
        },
    );
    std::thread::sleep(std::time::Duration::from_millis(3500));
    let _ = daemon.kill();
    let _ = daemon.wait();
    let daemon_cfg_calls: Vec<String> = std::fs::read_to_string(&git_log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("--get-regexp") || l.contains("--type=bool"))
        .map(String::from)
        .collect();
    assert!(
        daemon_cfg_calls.len() <= 2,
        "空闲守护跨越 3.5 秒不得每秒重读配置（客户端+服务端各最多 1 次）：{daemon_cfg_calls:?}"
    );
}
