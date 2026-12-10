//! U3-03 客户端主干同步、连服错码与版本补发路径回归测试：
//! 1. `follow_main` 与 `take_resolved_merge` 一律按 `reaction::classify` 走（不吞错、不把全部错折成 `main_conflict`）；
//! 2. 前台与常驻遇 `no_remote` / `config` 连服失败共用同一路径：记 `config` 警报、不算掉线；
//! 3. `push_change_for_request` 共用 `publish_plans`：遇关闭记 `server_closed:`、遇 `busy` 不记 `send:` 且不误拒、成功更新 `report.sent_versions`。

mod common;

use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::machine::Report;
use aigit_upstream::server::{ConnSession, Server};
use aigit_upstream::up::UPSTREAM_MAIN;
use common::{Mach, World};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn write_local_advance_injector(w: &World, name: &str, flag: &Path) -> PathBuf {
    let wrap = w.root.join("bin").join(name);
    common::write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"request\" ] && [ \"$2\" = \"--stream\" ]; then\n\
               while IFS= read -r line; do\n\
                 err_code=$(cat '{flag}' 2>/dev/null || true)\n\
                 if [ -n \"$err_code\" ] && printf '%s' \"$line\" | grep -q '\"op\":\"advance\"'; then\n\
                   printf '{{\"ok\":false,\"error\":\"%s\",\"message\":\"injected advance %s\",\"data\":null}}\\n' \"$err_code\" \"$err_code\"\n\
                 else\n\
                   printf '%s\\n' \"$line\" | '{real}' request\n\
                 fi\n\
               done\n\
               exit 0\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            flag = flag.display(),
            real = common::aigit_bin().display(),
        ),
    );
    wrap
}

struct LocalGitLink {
    server: Server,
    conn: ConnSession,
    local_run: aigit_upstream::run::Runner,
    server_dir: PathBuf,
    publish_override: Option<Value>,
}

impl LocalGitLink {
    fn new(w: &World, local_run: aigit_upstream::run::Runner) -> Self {
        let mut srv_run = aigit_upstream::run::Runner::new(&w.server);
        srv_run.envs = w.env.clone();
        srv_run.exe = Some(common::aigit_bin().into());
        let server = Server::open_with(&w.server, srv_run).unwrap();
        Self {
            server,
            conn: ConnSession::default(),
            local_run,
            server_dir: w.server.clone(),
            publish_override: None,
        }
    }

    fn hello(&mut self, machine_id: &str, site: &str) {
        let rep = self.server.handle_in_session(
            &mut self.conn,
            &json!({
                "op": "hello",
                "machine": machine_id,
                "since": null,
                "site": site,
                "daemon": false,
                "instance": "test-inst",
            }),
        );
        assert_eq!(rep["ok"], true, "{rep}");
    }
}

impl Link for LocalGitLink {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        if req["op"] == "publish"
            && let Some(reply) = &self.publish_override
        {
            return Ok(reply.clone());
        }
        Ok(self.server.handle_in_session(&mut self.conn, &req))
    }

    fn pushes(&mut self) -> Vec<Value> {
        vec![]
    }

    fn push(&mut self, refspecs: &[String]) -> LinkResult<()> {
        let mut args = vec!["push", "-q"];
        let srv = self.server_dir.to_string_lossy().into_owned();
        args.push(&srv);
        for r in refspecs {
            args.push(r.as_str());
        }
        self.local_run.git_ok(&args).unwrap();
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

fn commit_on_main(w: &World, m: &Mach, file: &str, text: &str, msg: &str) -> String {
    std::fs::write(m.repo.join(file), text).unwrap();
    w.git(&m.repo, &["add", file]);
    w.git(&m.repo, &["commit", "-q", "-m", msg]);
    w.git(&m.repo, &["rev-parse", "HEAD"])
}

fn clear_all_alarms(m: &aigit_upstream::machine::Machine) {
    for (k, _, _) in m.state.alarms().unwrap() {
        m.state.clear_alarm(&k).unwrap();
    }
}

fn alarm_kinds(m: &aigit_upstream::machine::Machine) -> Vec<String> {
    m.state
        .alarms()
        .unwrap()
        .into_iter()
        .map(|(k, _, _)| k)
        .collect()
}

#[test]
fn follow_main_classifies_local_advance_errors_via_reaction() {
    let w = World::new("u3-follow-classify");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    w.sync(&a);

    w.edit(&b, "f0.txt", 1, "beta-1");
    w.ok(&b.wt, &["land", "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);
    w.server_queue_run();
    let s1 = w.main_of(&w.server);

    let flag = w.root.join("follow-adv-err");
    let wrap = write_local_advance_injector(&w, "aigit-follow-wrap", &flag);
    let mut m = w.open_machine(&a);
    m.run.exe = Some(wrap.into_os_string());
    m.server_main = Some(s1);
    let mut link = LocalGitLink::new(&w, m.run.clone());

    for code in ["busy", "main_moved", "aigit"] {
        clear_all_alarms(&m);
        std::fs::write(&flag, code).unwrap();
        assert!(!aigit_upstream::down::follow_main(&mut m, &mut link).unwrap());
        assert!(alarm_kinds(&m).is_empty(), "{code} 不得记警报");
    }

    for code in ["offline", "timeout"] {
        clear_all_alarms(&m);
        std::fs::write(&flag, code).unwrap();
        let err = aigit_upstream::down::follow_main(&mut m, &mut link).unwrap_err();
        assert_eq!(err.code, code);
        assert!(alarm_kinds(&m).is_empty());
    }

    clear_all_alarms(&m);
    std::fs::write(&flag, "rewound").unwrap();
    assert!(!aigit_upstream::down::follow_main(&mut m, &mut link).unwrap());
    assert_eq!(alarm_kinds(&m), vec!["rewound"]);

    std::fs::write(&flag, "landing_outside").unwrap();
    assert!(!aigit_upstream::down::follow_main(&mut m, &mut link).unwrap());
    assert_eq!(alarm_kinds(&m), vec!["main_conflict"]);

    clear_all_alarms(&m);
    std::fs::write(&flag, "protocol").unwrap();
    let err = aigit_upstream::down::follow_main(&mut m, &mut link).unwrap_err();
    assert_eq!(err.code, "protocol");
    assert_eq!(alarm_kinds(&m), vec!["protocol"]);

    clear_all_alarms(&m);
    std::fs::write(&flag, "not_fast_forward").unwrap();
    let err = aigit_upstream::down::follow_main(&mut m, &mut link).unwrap_err();
    assert_eq!(err.code, "not_fast_forward");
    let alarms = m.state.alarms().unwrap();
    let (_, text, _) = alarms
        .iter()
        .find(|(k, _, _)| k == "sync")
        .unwrap_or_else(|| panic!("not_fast_forward 应记 sync 警报：{alarms:?}"));
    assert!(text.contains("not_fast_forward"), "{text}");
}

#[test]
fn take_resolved_merge_preserves_reaction_alarm_kinds() {
    let w = World::new("u3-resolved-merge-classify");
    let a = w.machine("alpha");
    let b = w.machine("beta");

    w.edit(&b, "f0.txt", 1, "from-beta");
    w.ok(&b.wt, &["land", "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);
    w.server_queue_run();
    let srv_main = w.main_of(&w.server);

    let content = std::fs::read_to_string(a.repo.join("f0.txt")).unwrap();
    let mut lines: Vec<String> = content.lines().map(String::from).collect();
    lines[0] = "from-alpha".into();
    commit_on_main(&w, &a, "f0.txt", &(lines.join("\n") + "\n"), "alpha");
    w.ok(&a.repo, &["status"]);
    w.sync(&a);

    // 合并服务器主干解冲突后再追加一条会被本机 mirror::intake 拒收的提交，
    // 确保 op:"main" 不会提前自动推进 refs/aigit/main，从而稳定走到 take_resolved_merge 的 op:"advance"。
    let merge = w
        .cmd(Path::new("git"), &a.repo)
        .args(["merge", "--no-edit", UPSTREAM_MAIN])
        .output()
        .unwrap();
    assert!(!merge.status.success());
    lines[0] = "resolved".into();
    std::fs::write(a.repo.join("f0.txt"), lines.join("\n") + "\n").unwrap();
    w.git(&a.repo, &["add", "f0.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "merge server main"]);
    commit_on_main(
        &w,
        &a,
        "hold.txt",
        "hold\n",
        "hold intake\n\nAigit-Change: 0123456789abcdef0123456789abcdef\n",
    );

    let flag = w.root.join("trm-adv-err");
    let wrap = write_local_advance_injector(&w, "aigit-trm-wrap", &flag);
    let mut m = w.open_machine(&a);
    m.run.exe = Some(wrap.into_os_string());
    m.server_main = Some(srv_main);
    let mut link = LocalGitLink::new(&w, m.run.clone());

    clear_all_alarms(&m);
    std::fs::write(&flag, "rewound").unwrap();
    aigit_upstream::up::main(&mut m, &mut link).unwrap();
    assert_eq!(
        alarm_kinds(&m),
        vec!["rewound"],
        "rewound 不得折成 main_conflict"
    );

    clear_all_alarms(&m);
    std::fs::write(&flag, "protocol").unwrap();
    let err = aigit_upstream::up::main(&mut m, &mut link).unwrap_err();
    assert_eq!(err.code, "protocol");
    assert_eq!(
        alarm_kinds(&m),
        vec!["protocol"],
        "protocol 不得折成 main_conflict"
    );

    clear_all_alarms(&m);
    std::fs::write(&flag, "not_fast_forward").unwrap();
    let err = aigit_upstream::up::main(&mut m, &mut link).unwrap_err();
    assert_eq!(err.code, "not_fast_forward");
    assert_eq!(
        alarm_kinds(&m),
        vec!["sync"],
        "SyncAlarm 不得折成 main_conflict"
    );

    clear_all_alarms(&m);
    std::fs::write(&flag, "busy").unwrap();
    aigit_upstream::up::main(&mut m, &mut link).unwrap();
    assert!(alarm_kinds(&m).is_empty(), "瞬时错不得记警报");
}

#[test]
fn foreground_and_daemon_record_config_alarm_not_offline_on_no_remote_and_bad_url() {
    let w = World::new("u3-connect-config");
    let a = w.machine("alpha");
    w.sync(&a);
    let good_url = w.git(
        &a.repo,
        &["config", "--local", "--get", "remote.origin.url"],
    );
    w.git(
        &a.repo,
        &["config", "--local", "aigit-upstream.alarmAfter", "0"],
    );

    // 1. 删掉 remote.origin.url -> PipeLink::connect 报 no_remote。
    w.git(
        &a.repo,
        &["config", "--local", "--unset", "remote.origin.url"],
    );
    let fg = w.aigit(&a.repo, &["upstream", "--json"]);
    assert_ne!(fg.code, 0, "{}", fg.out);
    assert_eq!(fg.json["error"], "no_remote", "{}", fg.out);
    let st_fg = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    let kinds_fg: Vec<&str> = st_fg["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["kind"].as_str())
        .collect();
    assert!(kinds_fg.contains(&"config"), "{st_fg}");
    assert!(!kinds_fg.contains(&"offline"), "{st_fg}");
    let db = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    assert!(
        db.meta("offline_since")
            .unwrap()
            .as_deref()
            .unwrap_or("")
            .is_empty()
    );
    db.clear_alarm("config").unwrap();
    drop(db);

    // 2. 常驻守护遇同一个 no_remote -> 同样记 config、不记 offline / offline_since。
    assert_eq!(w.aigit(&a.repo, &["upstream", "start"]).code, 0);
    struct Stop<'a>(&'a World, PathBuf);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            let _ = self.0.aigit(&self.1, &["upstream", "stop"]);
        }
    }
    let _guard = Stop(&w, a.repo.clone());
    aigit_plugin_kit::testing::wait_until(
        "常驻遇 no_remote 记 config",
        common::WAIT_LIMIT,
        || {
            let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
            st["alarms"]
                .as_array()
                .is_some_and(|l| l.iter().any(|x| x["kind"] == "config"))
        },
    );
    let st_d = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    let kinds_d: Vec<&str> = st_d["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["kind"].as_str())
        .collect();
    assert!(kinds_d.contains(&"config"), "{st_d}");
    assert!(!kinds_d.contains(&"offline"), "{st_d}");
    let db_ro = aigit_upstream::local::State::open_readonly(&a.repo.join(".git/aigit"))
        .unwrap()
        .unwrap();
    assert!(
        db_ro
            .meta("offline_since")
            .unwrap()
            .as_deref()
            .unwrap_or("")
            .is_empty()
    );
    drop(db_ro);
    drop(_guard);

    // 3. 设不支持的 https:// 地址（error = config）-> 前台同样记 config、不算掉线。
    w.git(
        &a.repo,
        &[
            "config",
            "--local",
            "remote.origin.url",
            "https://example.invalid/repo.git",
        ],
    );
    let db = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    db.clear_alarm("config").unwrap();
    drop(db);
    let fg_cfg = w.aigit(&a.repo, &["upstream", "--json"]);
    assert_ne!(fg_cfg.code, 0, "{}", fg_cfg.out);
    assert_eq!(fg_cfg.json["error"], "config", "{}", fg_cfg.out);
    let st_cfg = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert!(
        st_cfg["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == "config")
            && st_cfg["alarms"]
                .as_array()
                .unwrap()
                .iter()
                .all(|x| x["kind"] != "offline"),
        "{st_cfg}"
    );

    // 4. 恢复合法远端地址后，前台同步成功并清掉 config 警报。
    w.git(
        &a.repo,
        &["config", "--local", "remote.origin.url", &good_url],
    );
    w.sync(&a);
    let st_ok = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st_ok["alarms"], json!([]), "{st_ok}");
}

#[test]
fn push_change_for_request_updates_report_alarms_and_handles_closed_and_busy() {
    let w = World::new("u3-push-for-req");
    let a = w.machine("alpha");
    w.sync(&a);

    w.edit(&a, "f0.txt", 1, "v1");
    let cid = w.change(&a);
    w.sync(&a);

    w.edit(&a, "f0.txt", 1, "v2");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);

    let mut m = w.open_machine(&a);
    let id = m.machine_id().unwrap().unwrap();
    let site = aigit_upstream::identity::client_site(&m.git);
    let local_queue = aigit_upstream::up::read_local_queue(&m, &id).unwrap();
    assert_eq!(local_queue.waiting.len(), 1);

    // 1. 遇瞬时错 busy：不写 send:<cid> 警报，且本机排队请求留待下轮重试（不误拒）。
    {
        let mut link = LocalGitLink::new(&w, m.run.clone());
        link.hello(&id, &site);
        link.publish_override = Some(json!({"ok": false, "error": "busy", "message": "srv busy"}));
        let mut rep_busy = Report::default();
        aigit_upstream::up::reconcile_requests(&mut m, &mut link, &id, &local_queue, &mut rep_busy)
            .unwrap();
        assert!(!m.state.has_alarm(&format!("send:{cid}")).unwrap());
        assert_eq!(w.local_entries(&a)[0]["state"], "waiting");

        // 2. 遇非瞬时错 invalid：记 send:<cid> 警报。
        link.publish_override =
            Some(json!({"ok": false, "error": "invalid", "message": "bad commit"}));
        let mut rep_err = Report::default();
        aigit_upstream::up::reconcile_requests(&mut m, &mut link, &id, &local_queue, &mut rep_err)
            .unwrap();
        assert!(m.state.has_alarm(&format!("send:{cid}")).unwrap());

        // 3. 正常补发成功：更新 report.sent_versions 并清掉遗留 send:<cid> / server_closed:<cid>。
        w.edit(&a, "f0.txt", 1, "v3");
        w.ok(&a.wt, &["land", "--no-wait"]);
        w.local_queue_run(&a);
        let local_queue3 = aigit_upstream::up::read_local_queue(&m, &id).unwrap();
        m.state
            .alarm(
                &format!("server_closed:{cid}"),
                "stale",
                aigit_plugin_kit::now(),
            )
            .unwrap();
        link.publish_override = None;
        let mut rep_ok = Report::default();
        aigit_upstream::up::reconcile_requests(&mut m, &mut link, &id, &local_queue3, &mut rep_ok)
            .unwrap();
        assert_eq!(rep_ok.sent_versions, 1);
        assert_eq!(rep_ok.enqueued, 1);
        assert!(!m.state.has_alarm(&format!("send:{cid}")).unwrap());
        assert!(!m.state.has_alarm(&format!("server_closed:{cid}")).unwrap());
    }

    // 4. 服务器关掉改动后，本机改出新版并排队，push_change_for_request 遇关闭写 server_closed:<cid>。
    w.server_queue_run();
    w.sync(&a);
    w.edit(&a, "f1.txt", 1, "c2-v1");
    let cid2 = w.change(&a);
    w.sync(&a);

    let mut link = LocalGitLink::new(&w, m.run.clone());
    link.hello(&id, &site);
    let closed = link
        .call(json!({"op": "close", "change": cid2, "reason": "closed_on_server"}))
        .unwrap();
    assert_eq!(closed["ok"], true, "{closed}");
    w.edit(&a, "f1.txt", 1, "c2-v2");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let local_queue4 = aigit_upstream::up::read_local_queue(&m, &id).unwrap();
    let mut rep_closed = Report::default();
    aigit_upstream::up::reconcile_requests(&mut m, &mut link, &id, &local_queue4, &mut rep_closed)
        .unwrap();
    assert!(
        m.state.has_alarm(&format!("server_closed:{cid2}")).unwrap(),
        "push_change_for_request 遇服务器关闭必须写 server_closed:<改动>：{:?}",
        m.state.alarms().unwrap()
    );
}
