//! 回归 Lean `upformal5`（`formal/README.md` 第 24、25、26 条）六个形式化反例：
//! - 第 24 条：`orphan_lands_after_denial`、`orphan_lands_after_denied_cancel`、
//!   `orphan_lands_after_wanted_cancel`；
//! - 第 25 条：`wanted_cancel_lands_after_loss`、`stale_alarm_after_loss_ne_equal`；
//! - 第 26 条：`deny_cancel_lost_unseen`。

mod common;

use aigit_plugin_kit::git::Git;
use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::local::State;
use aigit_upstream::server::{ConnSession, Server};
use aigit_upstream::server_state::ServerState;
use common::{World, aigit_bin, write_exec};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

struct ServeProc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    call: i64,
}

impl ServeProc {
    fn spawn(w: &World) -> Self {
        let mut cmd = w.cmd(Path::new(common::UPSTREAM), &w.server);
        cmd.args(["serve", w.server.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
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
        writeln!(self.stdin, "{req}").unwrap();
        self.stdin.flush().unwrap();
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
}

impl Drop for ServeProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct ShowHookLink<'a> {
    server: Server,
    conn: ConnSession,
    on_show: Option<Box<dyn FnOnce() + 'a>>,
}

impl<'a> ShowHookLink<'a> {
    fn new(w: &World, on_show: impl FnOnce() + 'a) -> Self {
        Self {
            server: w.open_server(),
            conn: ConnSession::default(),
            on_show: Some(Box::new(on_show)),
        }
    }
}

impl Link for ShowHookLink<'_> {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        if req["op"] == "show"
            && let Some(f) = self.on_show.take()
        {
            f();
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

fn machine_id_and_site(w: &World, m: &common::Mach) -> (String, String) {
    let mid = w.aigit(&m.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let site = aigit_upstream::identity::client_site(&Git::discover(&m.repo, false).unwrap());
    (mid, site)
}

fn write_fail_retry_wrapper(w: &World) -> PathBuf {
    let wrap = w.root.join("aigit-fail-retry");
    write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"request\" ] && [ \"$2\" = \"--stream\" ]; then\n\
               while IFS= read -r line; do\n\
                 case \"$line\" in\n\
                   *'\"op\":\"retry\"'*)\n\
                     printf '{{\"ok\":false,\"error\":\"busy\",\"message\":\"simulated retry drop\",\"protocol\":1}}\\n'\n\
                     ;;\n\
                   *)\n\
                     printf '%s\\n' \"$line\" | '{real}' request\n\
                     ;;\n\
                 esac\n\
               done\n\
               exit 0\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            real = aigit_bin().display(),
        ),
    );
    wrap
}

fn push_and_enqueue_v2_on_server(w: &World, a: &common::Mach, change: &str, v1: &str) -> String {
    let v2 = w.edit(a, "f0.txt", 2, "newer-v2")["published"]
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
        Some(&json!({"op": "publish", "change": change, "commit": v2, "previous": v1}).to_string()),
    );
    assert_eq!(pub2.code, 0, "{}", pub2.out);
    let enq2 = w.aigit_in(
        &w.server,
        &["request"],
        Some(&json!({"op": "enqueue", "change": change, "version": v2}).to_string()),
    );
    assert_eq!(enq2.code, 0, "{}", enq2.out);
    v2
}

/// 第 24 条（`orphan_lands_after_denial`）：
/// 阶段 B 把旧版 v1 记为拒绝并经 `pre-land` 拒收前，必须先向服务器发 `cancel {if_request}`；
/// 即使 `v2` 被退回后孤儿写把 `v1` 晚送到服务器内核，也必须被 `withdrawn` 拒收，绝不落地。
#[test]
fn orphan_lands_after_denial() {
    let w = World::new("upformal5-orphan-denial");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "orphan-denial-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    w.sync(&a);
    let (mid, _) = machine_id_and_site(&w, &a);

    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e1 = w.local_entries(&a)[0]["entry"].as_i64().unwrap();
    let rid1 = format!("up/{mid}/{e1}/land/{v1}");

    // 另一侧把 v2 排进服务器队列；本机同步判 v1 过旧（ContentDenied）并收尾成 rejected。
    push_and_enqueue_v2_on_server(&w, &a, &change, &v1);
    w.sync(&a);
    w.local_queue_run(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "rejected");

    // 服务器上的 v2 被 hook 退回，随后放开 hook。
    w.deny(true);
    w.server_queue_run();
    w.deny(false);

    // 模拟 `serve` 被杀后残留子进程把原 `rid1` 的 `enqueue` 晚送到服务器内核：
    // 必须被 `withdrawn` 拒收，v1 绝不落地。
    let late = w.aigit_in(
        &w.server,
        &["request"],
        Some(
            &json!({
                "op": "enqueue",
                "change": change,
                "version": v1,
                "request_id": rid1,
            })
            .to_string(),
        ),
    );
    assert_ne!(
        late.code, 0,
        "orphan_lands_after_denial：已拒绝作废的请求号晚到 enqueue 必须被内核拒收：{}",
        late.out
    );
    assert_eq!(late.json["error"], "withdrawn", "{}", late.out);
    w.server_queue_run();
    assert!(
        w.server_landings().is_empty(),
        "orphan_lands_after_denial：已拒绝的 v1 绝不能经孤儿写落地"
    );
}

/// 第 24 条（`orphan_lands_after_denied_cancel`）：
/// 记下 `Denial::Rejected` 后 `pre_land_cancel` 凭 `denials` 直接放行本机取消；
/// 因写 `denials` 前已向服务器撤回 `rid1`，随后孤儿写晚到服务器内核也必须被 `withdrawn` 拒收。
#[test]
fn orphan_lands_after_denied_cancel() {
    let w = World::new("upformal5-orphan-denied-cancel");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "orphan-denied-cancel-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    w.sync(&a);
    let (mid, _) = machine_id_and_site(&w, &a);

    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e1 = w.local_entries(&a)[0]["entry"].as_i64().unwrap();
    let rid1 = format!("up/{mid}/{e1}/land/{v1}");

    push_and_enqueue_v2_on_server(&w, &a, &change, &v1);

    // 同步写入 denials，同时挡掉本地 retry 使本机条目留在 waiting，随后本机取消命中 denials 直接放行。
    let fail_retry = write_fail_retry_wrapper(&w);
    let out = w
        .cmd(Path::new(common::UPSTREAM), &a.repo)
        .env("AIGIT_EXE", &fail_retry)
        .args(["--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(w.local_entries(&a)[0]["state"], "waiting");

    let c = w.aigit(&a.repo, &["queue", "cancel", &e1.to_string(), "--json"]);
    assert_eq!(c.code, 0, "{} {}", c.out, c.err);
    assert_eq!(w.local_entries(&a)[0]["state"], "canceled");

    w.deny(true);
    w.server_queue_run();
    w.deny(false);

    let late = w.aigit_in(
        &w.server,
        &["request"],
        Some(
            &json!({
                "op": "enqueue",
                "change": change,
                "version": v1,
                "request_id": rid1,
            })
            .to_string(),
        ),
    );
    assert_ne!(
        late.code, 0,
        "orphan_lands_after_denied_cancel：凭 denials 放行取消后的孤儿写必须被拒收：{}",
        late.out
    );
    assert_eq!(late.json["error"], "withdrawn", "{}", late.out);
    w.server_queue_run();
    assert!(
        w.server_landings().is_empty(),
        "orphan_lands_after_denied_cancel：已取消的 v1 绝不能经孤儿写落地"
    );
}

/// 第 24 条（`orphan_lands_after_wanted_cancel`）：
/// 同步持 `pass.lock` 时来的取消记进 `want_cancel`，阶段 B 在发前发现 `want_cancel` 也必须
/// 先向服务器发 `cancel {if_request}`，再在本机取消；晚到孤儿写必须被内核以 `withdrawn` 拒收。
#[test]
fn orphan_lands_after_wanted_cancel() {
    let w = World::new("upformal5-orphan-wanted");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "orphan-wanted-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    w.sync(&a);
    let (mid, _) = machine_id_and_site(&w, &a);

    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e1 = w.local_entries(&a)[0]["entry"].as_i64().unwrap();
    let rid1 = format!("up/{mid}/{e1}/land/{v1}");

    // 阶段 B 调 `show` 期间（正持 `pass.lock`）发起取消 -> 写 `want_cancel`，阶段 B 收尾成 canceled。
    let mut m = w.open_machine(&a);
    let mut link = ShowHookLink::new(&w, || {
        let pend = w.aigit(&a.repo, &["queue", "cancel", &e1.to_string(), "--json"]);
        assert_ne!(pend.code, 0, "持锁取消应返回 cancel_pending：{}", pend.out);
        assert_eq!(pend.json["error"], "cancel_pending", "{}", pend.out);
    });
    m.pass(&mut link).unwrap();
    link.conn.disconnect();
    assert_eq!(w.local_entries(&a)[0]["state"], "canceled");

    // 孤儿写晚送到服务器内核：必须被 `withdrawn` 拒收。
    let late = w.aigit_in(
        &w.server,
        &["request"],
        Some(
            &json!({
                "op": "enqueue",
                "change": change,
                "version": v1,
                "request_id": rid1,
            })
            .to_string(),
        ),
    );
    assert_ne!(
        late.code, 0,
        "orphan_lands_after_wanted_cancel：阶段 B 取消后的孤儿写必须被拒收：{}",
        late.out
    );
    assert_eq!(late.json["error"], "withdrawn", "{}", late.out);
    w.server_queue_run();
    assert!(
        w.server_landings().is_empty(),
        "orphan_lands_after_wanted_cancel：阶段 B 取消的 v1 绝不能经孤儿写落地"
    );
}

/// 第 25 条（`wanted_cancel_lands_after_loss`）：
/// 旧连接持旧会话号；阶段 B 办理并发取消后 `server.db` 丢失，新会话重新 `hello`；
/// 即使重连次数正好撞上旧计数器值，旧连接的晚到 `enqueue` 仍必须被 `stale_session` 拒绝，
/// 且内核同样记了 `withdrawn`，绝不落地。
#[test]
fn wanted_cancel_lands_after_loss() {
    let w = World::new("upformal5-wanted-loss");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "wanted-loss-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    w.sync(&a);
    let (mid, site) = machine_id_and_site(&w, &a);

    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e1 = w.local_entries(&a)[0]["entry"].as_i64().unwrap();
    let rid1 = format!("up/{mid}/{e1}/land/{v1}");

    // 旧连接建会话（改前 epoch=2）。
    let mut c_old = ServeProc::spawn(&w);
    let h_old = c_old.rpc(json!({
        "op": "hello",
        "machine": mid,
        "since": null,
        "site": site,
        "instance": "alpha-inst",
    }));
    assert_eq!(h_old["ok"], true, "{h_old}");

    // 删除旧连接持有的锁文件不删进程，让同步通过（模拟旧连接释放/不同进程或同实例并发）。
    let _ = std::fs::remove_file(w.server.join(format!("aigit/upstream/sessions/{mid}.lock")));

    // 同步阶段 B 办理并发取消。
    let mut m = w.open_machine(&a);
    let mut link = ShowHookLink::new(&w, || {
        let pend = w.aigit(&a.repo, &["queue", "cancel", &e1.to_string(), "--json"]);
        assert_eq!(pend.json["error"], "cancel_pending", "{}", pend.out);
    });
    m.pass(&mut link).unwrap();
    link.conn.disconnect();
    assert_eq!(w.local_entries(&a)[0]["state"], "canceled");

    // 模拟服务器 `server.db` 丢失，随后新同步跑两次 `hello`（改前计数器归 1 再到 2，与 c_old 撞号）。
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(w.server.join(format!("aigit/upstream/server.db{suffix}")));
    }
    let _ = std::fs::remove_file(w.server.join(format!("aigit/upstream/sessions/{mid}.lock")));
    w.sync(&a);
    w.sync(&a);

    // 旧连接晚到的 `enqueue` 必须被 `stale_session` 拒绝，绝不落地。
    let late = c_old.rpc(json!({
        "op": "enqueue",
        "change": change,
        "version": v1,
        "request_id": rid1,
    }));
    assert_eq!(
        late["ok"], false,
        "wanted_cancel_lands_after_loss：server.db 丢失后旧连接写绝不能撞号通过：{late}"
    );
    assert_eq!(late["error"], "stale_session", "{late}");
    w.server_queue_run();
    assert!(
        w.server_landings().is_empty(),
        "wanted_cancel_lands_after_loss：已取消的 v1 绝不能在丢库撞号后落地"
    );
}

/// 第 25 条（`stale_alarm_after_loss_ne_equal`）：
/// 删除 `server.db` 后新连接连发多次 `hello`（改前计数器从 1 追到与旧连接相等），
/// 旧连接晚到的 `client_alarms: []` 仍必须被 `stale_session` 拒绝，不得抹掉新报的 `apart:<m>`。
#[test]
fn stale_alarm_after_loss_ne_equal() {
    let w = World::new("upformal5-alarm-loss-eq");
    let a = w.machine("alpha");
    w.sync(&a);
    let (mid, site) = machine_id_and_site(&w, &a);

    // 旧连接拿到第 2 代会话（改前 epoch=2）。
    let mut c_old = ServeProc::spawn(&w);
    let h_old = c_old.rpc(json!({
        "op": "hello",
        "machine": mid,
        "since": null,
        "site": site,
        "instance": "alpha-inst",
    }));
    assert_eq!(h_old["ok"], true, "{h_old}");

    // 模拟 server.db 与会话锁丢失重建，新连接发两次 hello（改前 cur 从 1 走到 2，与 c_old 相等）。
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(w.server.join(format!("aigit/upstream/server.db{suffix}")));
    }
    let _ = std::fs::remove_file(w.server.join(format!("aigit/upstream/sessions/{mid}.lock")));

    let mut c_new = ServeProc::spawn(&w);
    for step in 1..=2 {
        let h = c_new.rpc(json!({
            "op": "hello",
            "machine": mid,
            "since": null,
            "site": site,
            "instance": "alpha-inst",
        }));
        assert_eq!(h["ok"], true, "hello #{step}: {h}");
    }

    // 新会话上已报出 apart:<mid>。
    let st = ServerState::open(&w.server.join("aigit")).unwrap();
    let apart_key = format!("apart:{mid}");
    st.alarm(&apart_key, "rewound push refused", aigit_plugin_kit::now())
        .unwrap();

    // 旧连接滞留的 `client_alarms: []` 到达：必须按随机 session 拒绝为 stale_session 且保留 apart。
    let stale = c_old.rpc(json!({
        "op": "client_alarms",
        "machine": mid,
        "site": site,
        "client_alarms": [],
    }));
    assert_eq!(
        stale["ok"], false,
        "stale_alarm_after_loss_ne_equal：丢库重连后旧连接不得撞号放行：{stale}"
    );
    assert_eq!(stale["error"], "stale_session", "{stale}");
    assert!(
        st.alarms().unwrap().iter().any(|(k, _, _)| k == &apart_key),
        "stale_alarm_after_loss_ne_equal：旧连接晚到的 client_alarms: [] 不得抹掉 {apart_key}"
    );
}

/// 第 26 条（`deny_cancel_lost_unseen`）：
/// 1. 在删 `want_cancel` 与写 `denials` 之间注入写入中断：两者必须在同一笔 SQLite 事务里，
///    写 `denials` 失败时 `want_cancel` 一并回滚，绝不留下“两头都空”的窗口；
/// 2. 即便随后 `state.db` 丢失（`want_cancel`/`denials` 全失）再重启同步，服务器因已记下
///    `withdrawn_requests`，下轮同步也不会把该条目当新请求送出落地，而是收尾成 `canceled`。
#[test]
fn deny_cancel_lost_unseen() {
    let w = World::new("upformal5-deny-cancel-lost");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "lost-unseen-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    w.sync(&a);
    let (mid, _) = machine_id_and_site(&w, &a);

    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e1 = w.local_entries(&a)[0]["entry"].as_i64().unwrap();
    let rid1 = format!("up/{mid}/{e1}/land/{v1}");

    let git_a = Git::discover(&a.repo, false).unwrap();
    let db_path = git_a.data_dir.join("upstream").join("state.db");

    // 注入触发器：任何对 `denials` 的写入立刻中止，模拟在删 `want_cancel` 后、写 `denials` 前崩溃。
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER test_abort_denial_insert
             BEFORE INSERT ON denials
             BEGIN
                 SELECT RAISE(ABORT, 'simulated crash before denial insert');
             END;",
        )
        .unwrap();
    }

    let mut m = w.open_machine(&a);
    let mut link = ShowHookLink::new(&w, || {
        let pend = w.aigit(&a.repo, &["queue", "cancel", &e1.to_string(), "--json"]);
        assert_eq!(pend.json["error"], "cancel_pending", "{}", pend.out);
    });
    let res = m.pass(&mut link);
    link.conn.disconnect();
    drop(m);
    assert!(res.is_err(), "注入触发器应中止写入 denials");

    // 移除触发器（模拟崩溃后重启）。
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("DROP TRIGGER test_abort_denial_insert;")
            .unwrap();
    }

    // 1. 单笔事务检查：写 denials 回滚时，删 want_cancel 也必须一并回滚！
    let ro = State::open_readonly(&git_a.data_dir).unwrap().unwrap();
    assert!(
        ro.has_want_cancel(&rid1).unwrap(),
        "deny_cancel_lost_unseen：删 want_cancel 与写 denials 必须在同一笔事务里，写 denials 失败不得提前清掉 want_cancel"
    );
    drop(ro);

    // 2. 进一步模拟断电丢掉本地 state.db（want_cancel 与 denials 均丢失）后重启同步：
    // 因作废前已在服务器记下 withdrawn_requests，条目绝不能被当成新请求送出落地。
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(
            git_a
                .data_dir
                .join("upstream")
                .join(format!("state.db{suffix}")),
        );
    }
    w.sync(&a);
    w.server_queue_run();
    assert!(
        w.server_landings().is_empty(),
        "deny_cancel_lost_unseen：重启后条目绝不能被当成新请求送出落地"
    );
    assert_eq!(
        w.local_entries(&a)[0]["state"],
        "canceled",
        "服务器已记下 withdrawn_requests，重启同步后本机应自动收尾成 canceled"
    );
}
