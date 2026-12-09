//! 回归统一作废规则（items 7–10）：
//! - 旧格式请求号未排过也发 `cancel {if_request}` 写进 `withdrawn_requests`；
//! - `send_one` 收 `Queued` 带 `withdrawn`/`replaced` 当轮收尾不记 `enqueued`；
//! - `machine forget` 后随机会话号不与旧连接撞号；
//! - 撤回（`Revert`）与退回主干（`Rollback`）的 `cancel_late:` 在了结后自动清掉。

mod common;

use aigit_plugin_kit::git::Git;
use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::server::{ConnSession, Server};
use common::World;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

fn machine_id(w: &World, m: &common::Mach) -> String {
    w.aigit(&m.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string()
}

fn has_alarm(w: &World, m: &common::Mach, key: &str) -> bool {
    w.aigit(&m.repo, &["upstream", "status", "--json"]).json["alarms"]
        .as_array()
        .is_some_and(|l| l.iter().any(|x| x["kind"] == key))
}

fn offline_cancel_then_server_run(w: &World, a: &common::Mach, entry: i64) {
    let good_url = w.git(&a.repo, &["config", "remote.origin.url"]);
    w.git(
        &a.repo,
        &["config", "remote.origin.url", "/no/such/server.git"],
    );
    let pend = w.aigit(&a.repo, &["queue", "cancel", &entry.to_string(), "--json"]);
    assert_eq!(pend.json["error"], "cancel_pending", "{}", pend.out);
    w.server_queue_run();
    w.git(&a.repo, &["config", "remote.origin.url", &good_url]);
}

fn spawn_serve(w: &World) -> (Child, ChildStdin, BufReader<ChildStdout>) {
    let mut cmd = w.cmd(Path::new(common::UPSTREAM), &w.server);
    cmd.args(["serve", w.server.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    (child, stdin, stdout)
}

fn serve_rpc(stdin: &mut ChildStdin, stdout: &mut BufReader<ChildStdout>, req: Value) -> Value {
    writeln!(stdin, "{req}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    loop {
        line.clear();
        assert!(stdout.read_line(&mut line).unwrap() > 0);
        let v: Value = serde_json::from_str(&line).unwrap();
        if v.get("push").is_none() {
            return v;
        }
    }
}

/// 撤回（`Revert`）的 `cancel_late:<rid>` 警报在生效期间保留，在改动重新落回主干后自动清掉。
#[test]
fn revert_cancel_late_auto_clears_on_reland() {
    let w = World::new("retire-cancel-late-revert");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "cl-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let c1 = w.change(&a);
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    w.server_queue_run();
    w.sync(&a);
    let landing1 = w.main_of(&w.server);

    w.ok(&a.repo, &["revert", &landing1, "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    let rev_entry = w.local_entries(&a).last().unwrap()["entry"]
        .as_i64()
        .unwrap();
    let mid = machine_id(&w, &a);
    let rev_alarm = format!("cancel_late:up/{mid}/{rev_entry}/revert/{landing1}");

    offline_cancel_then_server_run(&w, &a, rev_entry);
    w.sync(&a);
    assert!(has_alarm(&w, &a, &rev_alarm), "撤回晚取消应记 {rev_alarm}");
    w.sync(&a);
    assert!(
        has_alarm(&w, &a, &rev_alarm),
        "撤回仍在主干生效时应保留 {rev_alarm}"
    );

    let reland = w.aigit_in(
        &w.server,
        &["request"],
        Some(&json!({"op": "enqueue", "change": c1, "version": v1}).to_string()),
    );
    assert_eq!(reland.code, 0, "{}", reland.out);
    w.server_queue_run();
    w.sync(&a);
    assert!(
        !has_alarm(&w, &a, &rev_alarm),
        "撤回对应的改动重新落地后，应自动清掉 {rev_alarm}"
    );
}

/// 退回主干（`Rollback`）的 `cancel_late:<rid>` 警报在生效期间保留，在不再 live 后自动清掉。
#[test]
fn rollback_cancel_late_auto_clears_when_no_longer_live() {
    let w = World::new("retire-cancel-late-rollback");
    let a = w.machine("alpha");
    let base_main = w.main_of(&w.server);
    w.edit(&a, "f0.txt", 1, "rb-v1");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    w.server_queue_run();
    w.sync(&a);
    let pre_rb_main = w.main_of(&w.server);
    assert_ne!(pre_rb_main, base_main);

    w.ok(&a.repo, &["revert", "--to", &base_main, "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    let rb_entry = w.local_entries(&a).last().unwrap()["entry"]
        .as_i64()
        .unwrap();
    let mid = machine_id(&w, &a);
    let rb_alarm = format!("cancel_late:up/{mid}/{rb_entry}/rollback/{base_main}");

    offline_cancel_then_server_run(&w, &a, rb_entry);
    w.sync(&a);
    w.local_queue_run(&a);
    assert!(
        has_alarm(&w, &a, &rb_alarm),
        "退回主干晚取消应记 {rb_alarm}"
    );
    w.sync(&a);
    assert!(
        has_alarm(&w, &a, &rb_alarm),
        "退回主干仍在生效时应保留 {rb_alarm}"
    );

    // 服务器用 git 退回主干恢复到 pre_rb_main（退回提交不再在主干第一父线上，live == false）。
    w.git(&w.server, &["update-ref", common::MAIN, &pre_rb_main]);
    w.sync(&a);
    assert!(
        !has_alarm(&w, &a, &rb_alarm),
        "退回主干在服务器上不再 live 后，应自动清掉 {rb_alarm}"
    );
}

/// 回归第 7 条：取消从未排上服务器的本机条目时，旧格式请求号同样发 `cancel {if_request}` 写进 `withdrawn_requests`。
#[test]
fn legacy_rid_fenced_even_when_unqueued() {
    let w = World::new("retire-item-7-legacy");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "legacy-fence-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    w.sync(&a);
    let mid = machine_id(&w, &a);

    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e1 = w.local_entries(&a)[0]["entry"].as_i64().unwrap();
    let old_rid = format!("up/{mid}/{e1}/{v1}");
    let c1 = w.aigit(&a.repo, &["queue", "cancel", &e1.to_string(), "--json"]);
    assert_eq!(c1.code, 0, "{} {}", c1.out, c1.err);
    let late_old = w.aigit_in(
        &w.server,
        &["request"],
        Some(
            &json!({
                "op": "enqueue",
                "change": change,
                "version": v1,
                "request_id": old_rid,
            })
            .to_string(),
        ),
    );
    assert_ne!(
        late_old.code, 0,
        "旧格式请求号也必须被撤回栏栅拦住：{}",
        late_old.out
    );
    assert_eq!(late_old.json["error"], "withdrawn", "{}", late_old.out);
}

/// 回归第 8 条：`send_one` 收到 `Queued` 带 `withdrawn: true` 或 `replaced: true` 时当轮直接收尾，不记 `enqueued`。
#[test]
fn queued_withdrawn_and_replaced_settle_same_pass() {
    for (flag, tag) in [("withdrawn", "wd"), ("replaced", "rp")] {
        let w = World::new(&format!("retire-item-8-{tag}"));
        let a = w.machine("alpha");
        let v1 = w.edit(&a, "f0.txt", 1, &format!("queued-{tag}"))["published"]
            .as_str()
            .unwrap()
            .to_string();
        w.sync(&a);
        let mid = machine_id(&w, &a);
        w.ok(&a.wt, &["land", "--no-wait"]);
        w.local_queue_run(&a);
        let e1 = w.local_entries(&a)[0]["entry"].as_i64().unwrap();
        let rid1 = format!("up/{mid}/{e1}/land/{v1}");

        struct FlagQueuedLink {
            server: Server,
            conn: ConnSession,
            rid: String,
            flag: &'static str,
        }
        impl Link for FlagQueuedLink {
            fn call(&mut self, req: Value) -> LinkResult<Value> {
                if req["op"] == "enqueue" && req["request_id"] == self.rid {
                    let mut out = json!({
                        "ok": true,
                        "entry": 99,
                        "state": "queued",
                        "withdrawn": false,
                        "replaced": false,
                        "request_id": self.rid,
                    });
                    out[self.flag] = json!(true);
                    return Ok(out);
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

        let mut m = w.open_machine(&a);
        let mut fl = FlagQueuedLink {
            server: w.open_server(),
            conn: ConnSession::default(),
            rid: rid1,
            flag,
        };
        let report = m.pass(&mut fl).unwrap();
        fl.conn.disconnect();
        assert_eq!(report.enqueued, 0, "Queued 带 {flag}=true 不得记 enqueued");
        assert_eq!(
            w.local_entries(&a)[0]["state"],
            "canceled",
            "Queued 带 {flag}=true 应在同一轮直接取消本机条目"
        );
    }
}

/// 回归第 9 条：`machine forget` 删掉 `sessions` 行后新连接的随机会话号绝不与旧连接撞号。
#[test]
fn machine_forget_new_random_session_never_collides_with_old_connection() {
    let w = World::new("retire-forget-session");
    let a = w.machine("alpha");
    w.sync(&a);
    let mid = machine_id(&w, &a);
    let site = aigit_upstream::identity::client_site(&Git::discover(&a.repo, false).unwrap());

    let (mut c_old, mut in_old, mut out_old) = spawn_serve(&w);
    let h_old = serve_rpc(
        &mut in_old,
        &mut out_old,
        json!({"call": 1, "op": "hello", "machine": mid, "since": null, "site": site, "instance": "i-old"}),
    );
    assert_eq!(h_old["ok"], true, "{h_old}");

    assert_eq!(
        w.aigit(
            &w.server,
            &["upstream", "machine", "forget", &mid, "--json"]
        )
        .code,
        0
    );
    let _ = std::fs::remove_file(w.server.join(format!("aigit/upstream/sessions/{mid}.lock")));
    let (mut c_new, mut in_new, mut out_new) = spawn_serve(&w);
    for call in 1..=3 {
        let h = serve_rpc(
            &mut in_new,
            &mut out_new,
            json!({"call": call, "op": "hello", "machine": mid, "since": null, "site": site, "instance": "i-new"}),
        );
        assert_eq!(h["ok"], true, "{h}");
        assert_ne!(h["session"], h_old["session"]);
    }
    let stale = serve_rpc(
        &mut in_old,
        &mut out_old,
        json!({"call": 2, "op": "client_alarms", "machine": mid, "client_alarms": []}),
    );
    assert_eq!(stale["ok"], false, "{stale}");
    assert_eq!(stale["error"], "stale_session", "{stale}");
    let _ = c_old.kill();
    let _ = c_old.wait();
    let _ = c_new.kill();
    let _ = c_new.wait();
}
