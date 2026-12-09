//! 握手与探针回归测试：
//! - 只读 `info` 返回服务器事实，不登记、不开会话、不触发 `watch_events`；
//! - `hello` 必须带非空 `machine`，回答等于 `info` 加上会话字段；空 `machine` 的旧探针走兼容按 `info` 回答；
//! - `install` 探针优先用 `info`，旧服务器回 `usage` 时退回空机器 `hello`；
//! - `op:"main"` 返回非 `ok` 时 `info`/`hello` 回 `aigit` 码，不再退回 `git rev-parse`；
//! - `client_alarms` 对新服务器不发 `local_main`、不再丢弃回答错误，出错按反应表处理；
//! - 取消共用同一 `handshake` 路径（核对 `mail_box` 与更新 `server_ops`，`server_changed` 仍拒取消）。

mod common;

use aigit_plugin_kit::git::Git;
use aigit_upstream::land::{Decision, pre_land_cancel_with_link};
use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::run::Runner;
use aigit_upstream::server::{ConnSession, Server};
use common::{World, aigit_bin, write_exec};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

struct ServeProc {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    call: i64,
}

impl ServeProc {
    fn spawn(w: &World, extra_env: &[(&str, &str)]) -> Self {
        let mut cmd = w.cmd(Path::new(common::UPSTREAM), &w.server);
        cmd.args(["serve", w.server.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            call: 1,
        }
    }

    fn rpc(&mut self, mut req: Value) -> Value {
        let id = self.call;
        self.call += 1;
        req["call"] = json!(id);
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        loop {
            line.clear();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "serve 提前退出"
            );
            let v: Value = serde_json::from_str(&line).unwrap();
            if v.get("push").is_some() {
                continue;
            }
            assert_eq!(v["re"], json!(id), "{v}");
            return v;
        }
    }

    fn close(mut self) {
        self.stdin.take();
        let _ = self.child.wait();
    }
}

impl Drop for ServeProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn assert_info_facts(ans: &Value) {
    assert_eq!(ans["ok"], true, "{ans}");
    assert_eq!(ans["protocol"], json!(aigit_upstream::PROTOCOL), "{ans}");
    assert!(
        ans["server_machine"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "{ans}"
    );
    assert!(ans["main"].as_str().is_some_and(|s| !s.is_empty()), "{ans}");
    assert!(ans["last_event"].is_i64(), "{ans}");
    assert!(
        ans["merge_rules"].as_str().is_some_and(|s| !s.is_empty()),
        "{ans}"
    );
    assert_eq!(ans["lands"], json!(true), "{ans}");
    assert!(ans.get("mail_box").is_some(), "{ans}");
    let ops = ans["ops"].as_array().expect("ops 应为数组");
    assert!(ops.iter().any(|v| v == "info"), "ops 应含 info：{ans}");
    assert!(ops.iter().any(|v| v == "hello"), "ops 应含 hello：{ans}");
}

#[test]
fn info_and_legacy_empty_hello_return_facts_without_session_or_event_watch() {
    let w = World::new("hs-info-no-sess");
    let srv_db = w.server.join("aigit/upstream/server.db");
    let mail_db = w.server.join("aigit/upstream/mail.db");

    let log = w.root.join("aigit-info.log");
    let wrap = w.root.join("aigit-info-wrap");
    write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            aigit_bin().display()
        ),
    );

    // 1. op:"info" 不开会话、不建库、不唤醒 watch_events；之后发写操作仍报 stale_session。
    let mut c = ServeProc::spawn(&w, &[("AIGIT_EXE", wrap.to_str().unwrap())]);
    let info = c.rpc(json!({"op": "info"}));
    assert_info_facts(&info);
    assert!(info.get("session").is_none(), "info 不应带 session：{info}");
    assert!(!srv_db.exists(), "info 不得建 server.db");
    assert!(!mail_db.exists(), "info 不得建 mail.db");

    let write_after_info = c.rpc(json!({"op": "client_alarms", "client_alarms": []}));
    assert_eq!(write_after_info["ok"], false, "{write_after_info}");
    assert_eq!(
        write_after_info["error"], "stale_session",
        "info 后不应拥有会话：{write_after_info}"
    );

    // 2. 兼容旧探针：空 machine 的 hello 当 info 回答，同样不建库、不开会话、不唤醒 watch_events。
    let legacy = c.rpc(json!({
        "op": "hello",
        "machine": "",
        "since": Value::Null,
        "site": "",
        "daemon": false,
    }));
    assert_info_facts(&legacy);
    assert!(
        legacy.get("session").is_none() || legacy["session"].is_null(),
        "空机器兼容 hello 不应带有效 session：{legacy}"
    );
    assert!(!srv_db.exists(), "空机器兼容 hello 不得建 server.db");
    assert!(!mail_db.exists(), "空机器兼容 hello 不得建 mail.db");

    // 3. 缺 machine 字段的 hello 直接按 usage 拒绝。
    let missing_m = c.rpc(json!({"op": "hello", "since": Value::Null, "site": "h:/r"}));
    assert_eq!(missing_m["ok"], false, "{missing_m}");
    assert_eq!(missing_m["error"], "usage", "{missing_m}");

    std::thread::sleep(std::time::Duration::from_millis(120));
    c.close();
    let calls = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        !calls.lines().any(|l| l.starts_with("events ")),
        "info 与空机器兼容 hello 不得触发 watch_events 起 aigit events：{calls}"
    );

    // 4. 正常带非空 machine 的 hello 返回 info 全部事实加上 session，并真正开会话。
    let mut c2 = ServeProc::spawn(&w, &[]);
    let h = c2
        .rpc(json!({"op": "hello", "machine": "m-real", "since": Value::Null, "site": "h:/real"}));
    assert_info_facts(&h);
    assert!(
        h["session"].as_str().is_some_and(|s| !s.is_empty()),
        "正常 hello 应返回非空随机会话号：{h}"
    );
    c2.close();
}

#[test]
fn install_probe_uses_info_and_falls_back_to_empty_hello_on_old_server() {
    let w = World::new("hs-probe-fallback");

    // 1. 连现行服务器：install 探针发 op:"info"，不发 hello。
    let rpc_log = w.root.join("probe-rpc.log");
    let ssh_wrap = w.root.join("ssh-log-probe");
    write_exec(
        &ssh_wrap,
        &format!(
            "#!/bin/sh\nshift\ntee -a '{}' | '{}' serve '{}'\n",
            rpc_log.display(),
            common::UPSTREAM,
            w.server.display(),
        ),
    );
    let repo1 = w.root.join("cli-new");
    w.git(
        &w.root,
        &["clone", "-q", w.server.to_str().unwrap(), "cli-new"],
    );
    w.ok(&repo1, &["init"]);
    w.git(
        &repo1,
        &["remote", "set-url", "origin", "fakehost:/srv/repo"],
    );
    w.git(
        &repo1,
        &["config", "aigit-upstream.ssh", ssh_wrap.to_str().unwrap()],
    );
    let r1 = w.aigit(&repo1, &["upstream", "install", "--json"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    let sent1 = std::fs::read_to_string(&rpc_log).unwrap_or_default();
    assert!(
        sent1.lines().any(|l| l.contains("\"op\":\"info\"")),
        "install 探针应改用 op:info：{sent1}"
    );
    assert!(
        !sent1.lines().any(|l| l.contains("\"op\":\"hello\"")),
        "新服务器支持 info 时 install 探针不应再发 hello：{sent1}"
    );

    // 2. 连不认识 info 的旧服务器（对 info 回 usage，对空 machine hello 正常回）：自动退回空机器 hello 并安装成功。
    let srv_info = w
        .aigit_in(&w.server, &["request"], Some(r#"{"op":"main"}"#))
        .json;
    let srv_main = srv_info["main"].as_str().unwrap().to_string();
    let srv_machine = srv_info["machine"].as_str().unwrap().to_string();
    let old_log = w.root.join("probe-old.log");
    let old_ssh = w.root.join("ssh-old-srv");
    write_exec(
        &old_ssh,
        &format!(
            "#!/bin/sh\n\
             while IFS= read -r line; do\n\
               printf '%s\\n' \"$line\" >> '{log}'\n\
               case \"$line\" in\n\
                 *'\"op\":\"info\"'*)\n\
                   printf '{{\"re\":1,\"ok\":false,\"error\":\"usage\",\"message\":\"服务器不认识的请求：info\"}}\\n'\n\
                   ;;\n\
                 *'\"op\":\"hello\"'*)\n\
                   printf '{{\"re\":2,\"ok\":true,\"protocol\":1,\"main\":\"{main}\",\"server_machine\":\"{sm}\",\"last_event\":1,\"merge_rules\":\"r\",\"mail_box\":null,\"session\":null}}\\n'\n\
                   ;;\n\
               esac\n\
             done\n",
            log = old_log.display(),
            main = srv_main,
            sm = srv_machine,
        ),
    );
    let repo2 = w.root.join("cli-old");
    w.git(
        &w.root,
        &["clone", "-q", w.server.to_str().unwrap(), "cli-old"],
    );
    w.ok(&repo2, &["init"]);
    w.git(
        &repo2,
        &["remote", "set-url", "origin", "fakehost:/srv/repo"],
    );
    w.git(
        &repo2,
        &["config", "aigit-upstream.ssh", old_ssh.to_str().unwrap()],
    );
    let r2 = w.aigit(&repo2, &["upstream", "install", "--json"]);
    assert_eq!(
        r2.code, 0,
        "旧服务器应退回空机器 hello 并安装成功：{} {}",
        r2.out, r2.err
    );
    let sent2 = std::fs::read_to_string(&old_log).unwrap_or_default();
    assert!(sent2.contains("\"op\":\"info\""), "{sent2}");
    assert!(sent2.contains("\"op\":\"hello\""), "{sent2}");
    assert!(sent2.contains("\"machine\":\"\""), "{sent2}");
}

#[test]
fn info_and_hello_return_aigit_error_when_center_main_fails() {
    let w = World::new("hs-main-fail");
    let fail_flag = w.root.join("fail-main");
    let wrap = w.root.join("aigit-fail-main");
    write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"request\" ] && [ \"$2\" = \"--stream\" ]; then\n\
               while IFS= read -r line; do\n\
                 if [ -f '{flag}' ]; then\n\
                   printf '{{\"ok\":false,\"error\":\"db\",\"message\":\"injected main failure\"}}\\n'\n\
                 else\n\
                   printf '%s\\n' \"$line\" | '{real}' request\n\
                 fi\n\
               done\n\
               exit 0\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            flag = fail_flag.display(),
            real = aigit_bin().display(),
        ),
    );
    let mut run = Runner::new(&w.server);
    run.envs = w.env.clone();
    run.exe = Some(wrap.into_os_string());
    let srv = Server::open_with(&w.server, run).unwrap();
    // Server::open 成功后打开故障开关：refs/aigit/main 仍在磁盘上，但 info/hello 不得退回 git rev-parse。
    std::fs::write(&fail_flag, "1").unwrap();

    let mut conn = ConnSession::default();
    let info_ans = srv.handle_in_session(&mut conn, &json!({"op": "info"}));
    assert_eq!(info_ans["ok"], false, "{info_ans}");
    assert_eq!(info_ans["error"], "aigit", "{info_ans}");
    assert!(
        info_ans["message"]
            .as_str()
            .is_some_and(|m| m.contains("injected main failure")),
        "{info_ans}"
    );

    let hello_ans = srv.handle_in_session(
        &mut conn,
        &json!({"op": "hello", "machine": "m1", "since": Value::Null, "site": "h:/x"}),
    );
    assert_eq!(hello_ans["ok"], false, "{hello_ans}");
    assert_eq!(hello_ans["error"], "aigit", "{hello_ans}");
    assert!(
        hello_ans["message"]
            .as_str()
            .is_some_and(|m| m.contains("injected main failure")),
        "{hello_ans}"
    );
}

struct SpyAlarmsLink {
    srv: Server,
    conn: ConnSession,
    seen_client_alarms: Vec<Value>,
    override_client_alarms: Option<Value>,
    strip_info_from_ops: bool,
}

impl Link for SpyAlarmsLink {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        if req["op"] == "main_in" {
            return Ok(json!({
                "ok": false,
                "error": "conflict",
                "message": "simulated main conflict",
                "data": {"paths": ["c.txt"]},
            }));
        }
        if req["op"] == "client_alarms" {
            self.seen_client_alarms.push(req.clone());
            if let Some(reply) = self.override_client_alarms.clone() {
                return Ok(reply);
            }
        }
        let mut ans = self.srv.handle_in_session(&mut self.conn, &req);
        if req["op"] == "hello"
            && self.strip_info_from_ops
            && let Some(ops) = ans["ops"].as_array_mut()
        {
            ops.retain(|v| v != "info");
        }
        Ok(ans)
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

#[test]
fn client_alarms_omits_local_main_on_modern_server_and_propagates_non_transient_errors() {
    let w = World::new("hs-client-alarms");
    let a = w.machine("alpha");
    w.sync(&a);

    // 在服务器与 alpha 上制造冲突提交，令一轮 pass 内 main_in 报 conflict 并触发末尾 client_alarms。
    let srv_wt = w.root.join("srv-wt");
    w.ok(&w.server, &["connect", srv_wt.to_str().unwrap()]);
    std::fs::write(srv_wt.join("c.txt"), "server\n").unwrap();
    w.ok(&srv_wt, &["publish"]);
    w.ok(&srv_wt, &["land", "--no-wait"]);
    w.server_queue_run();

    std::fs::write(a.repo.join("c.txt"), "alpha\n").unwrap();
    w.git(&a.repo, &["add", "c.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "alpha-conflict"]);
    w.ok(&a.repo, &["status"]);

    // 1. 新服务器（ops 含 info）：client_alarms 不发 local_main；服务端报非瞬时错时 pass 向上报错不吞掉。
    let mut m = w.open_machine(&a);
    let mut link = SpyAlarmsLink {
        srv: w.open_server(),
        conn: ConnSession::default(),
        seen_client_alarms: vec![],
        override_client_alarms: Some(json!({
            "ok": false,
            "error": "role_conflict",
            "message": "server role broken",
        })),
        strip_info_from_ops: false,
    };
    let err = m.pass(&mut link).unwrap_err();
    assert_eq!(
        err.code, "role_conflict",
        "client_alarms 报错不得再被丢弃：{err:?}"
    );
    assert_eq!(link.seen_client_alarms.len(), 1);
    assert!(
        link.seen_client_alarms[0].get("local_main").is_none(),
        "对新服务器发 client_alarms 不应再带 local_main：{:?}",
        link.seen_client_alarms[0]
    );

    // 2. 瞬时错（busy）：按反应表不报错失败。
    m.state.clear_divergence().unwrap();
    link.seen_client_alarms.clear();
    link.override_client_alarms = Some(json!({
        "ok": false,
        "error": "busy",
        "message": "try again",
    }));
    m.pass(&mut link).expect("瞬时错按反应表不应拖垮同步");
    assert_eq!(link.seen_client_alarms.len(), 1);

    // 3. 旧服务器兼容（ops 不含 info）：经 compat 在 client_alarms 补发 local_main。
    m.state.clear_divergence().unwrap();
    link.seen_client_alarms.clear();
    link.override_client_alarms = None;
    link.strip_info_from_ops = true;
    m.pass(&mut link).unwrap();
    assert_eq!(link.seen_client_alarms.len(), 1);
    assert!(
        link.seen_client_alarms[0]["local_main"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "对旧服务器（无 info）应经 compat 保留 local_main：{:?}",
        link.seen_client_alarms[0]
    );
}

#[test]
fn cancel_shares_handshake_checking_mailbox_and_rejecting_server_changed() {
    let w = World::new("hs-cancel-unified");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "cancel-hs");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);

    // 给服务器建信箱，先同步记下旧 mail_box，再重建 mail.db 换箱。
    let mb_old = aigit_upstream::mail::MailBox::open(&w.server.join("aigit")).unwrap();
    let old_box = mb_old.box_id().unwrap();
    drop(mb_old);
    w.sync(&a);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(w.server.join(format!("aigit/upstream/mail.db{suffix}")));
    }
    let mb_new = aigit_upstream::mail::MailBox::open(&w.server.join("aigit")).unwrap();
    let new_box = mb_new.box_id().unwrap();
    assert_ne!(old_box, new_box);
    drop(mb_new);

    let entry = w.local_entries(&a)[0].clone();
    let mut cancel_in = entry.clone();
    cancel_in["stage"] = json!("cancel");
    let git_a = Git::discover(&a.repo, false).unwrap();

    struct RealLink {
        srv: Server,
        conn: ConnSession,
    }
    impl Link for RealLink {
        fn call(&mut self, req: Value) -> LinkResult<Value> {
            Ok(self.srv.handle_in_session(&mut self.conn, &req))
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

    // 取消走同一个 handshake：核对 mail_box（更新并记 mailbox_reset），仍正常放行取消。
    let mut link = RealLink {
        srv: w.open_server(),
        conn: ConnSession::default(),
    };
    let dec = pre_land_cancel_with_link(&git_a, &cancel_in, &mut link).unwrap();
    assert_eq!(dec, Decision::Allow, "换信箱不应阻断正常取消：{dec:?}");
    let st = aigit_upstream::local::State::open_readonly(&git_a.data_dir)
        .unwrap()
        .unwrap();
    assert_eq!(
        st.meta(aigit_upstream::identity::MAIL_BOX_KEY)
            .unwrap()
            .as_deref(),
        Some(new_box.as_str()),
        "取消共用 handshake 时应核对并更新 mail_box"
    );
    assert!(
        st.has_alarm("mailbox_reset").unwrap(),
        "取消共用 handshake 时换箱应记 mailbox_reset"
    );
}
