//! 无状态排队请求对账回归测试（F-01 与 F-12 第 1、4、5 组）：
//! - 合单取消（第一节第 4 条）：A、B 合单后 B 取消条目留着照样落地，A 再取消条目才被取消；
//! - `busy`/`stale_session`/断流/`detail.infra` 留着下轮重试，不变成本机 `rejected`；
//! - 联网取消出错区分断网与环境故障：服务器换了、协议错、同号冲突或本机调不起 `aigit`
//!   一律返 `deny` + `infra: true`（内核记 `cancel_refused` + `data.infra: true`），绝不放行也不谎报断网。

mod common;

use aigit_plugin_kit::git::Git;
use aigit_upstream::land::pre_land_cancel_with_link;
use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::machine::Machine;
use aigit_upstream::run::Runner;
use aigit_upstream::server::{ConnSession, Server};
use common::{Mach, World, aigit_bin, write_exec};
use serde_json::{Value, json};
use std::collections::VecDeque;

struct InjectLink {
    server: Server,
    conn: ConnSession,
    overrides: VecDeque<(&'static str, Value)>,
}

impl InjectLink {
    fn new(w: &World) -> Self {
        let mut run = Runner::new(&w.server);
        run.envs = w.env.clone();
        run.exe = Some(aigit_bin().into());
        Self {
            server: Server::open_with(&w.server, run).unwrap(),
            conn: ConnSession::default(),
            overrides: VecDeque::new(),
        }
    }

    fn push_reply(&mut self, op: &'static str, reply: Value) {
        self.overrides.push_back((op, reply));
    }
}

impl Link for InjectLink {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        if let Some((op, _)) = self.overrides.front()
            && req["op"].as_str() == Some(*op)
        {
            let (_, reply) = self.overrides.pop_front().unwrap();
            return Ok(reply);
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

fn open_machine(w: &World, m: &Mach) -> Machine {
    let mut mach = Machine::open(&m.repo).unwrap();
    mach.run.envs = w.env.clone();
    mach.run.exe = Some(aigit_bin().into());
    mach
}

fn enqueue_remote_version(w: &World, m: &Mach, change: &str, version: &str) -> i64 {
    let req = json!({"op": "enqueue", "change": change, "version": version}).to_string();
    let res = w.aigit_in(&m.repo, &["request"], Some(&req));
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    w.local_queue_run(m);
    res.json["entry"].as_i64().unwrap()
}

#[test]
fn shared_entry_cancel_withdraws_one_machine_and_cancels_when_all_withdraw() {
    let w = World::new("f01-shared-cancel");
    let a = w.machine("alpha");
    let b = w.machine("beta");

    // 场景 1：A、B 合单 -> B 取消，条目留着并照样落地。
    let v1 = w.edit(&a, "f0.txt", 1, "shared-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let ch = w.change(&a);
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    w.sync(&b);

    let b_e1 = enqueue_remote_version(&w, &b, &ch, &v1);
    w.sync(&b);
    let sq = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(sq.len(), 1, "A 与 B 应合在服务器同一条目：{sq:?}");
    let srv_e1 = sq[0]["entry"].as_i64().unwrap();

    // B 取消：B 自己取消成功，服务器条目留着（queued）且照样落地。
    let cb = w.aigit(&b.repo, &["queue", "cancel", &b_e1.to_string(), "--json"]);
    assert_eq!(
        cb.code, 0,
        "合单下 B 应可撤回自己的请求：{} {}",
        cb.out, cb.err
    );
    assert_eq!(cb.json["state"], "canceled", "{}", cb.out);
    let sq_after_b = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        sq_after_b[0]["state"], "queued",
        "A 还在等，服务器条目 {srv_e1} 必须留着：{sq_after_b:?}"
    );
    w.server_queue_run();
    w.sync(&a);
    assert_eq!(w.server_landings(), vec![v1]);
    assert_eq!(w.local_entries(&a)[0]["state"], "landed");

    // 场景 2：A、B 再次合单 -> B 先取消（条目留着）-> A 再取消（条目真正取消，不落地）。
    w.edit(&a, "f0.txt", 2, "shared-v2");
    let ch2 = w.change(&a);
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    let a_last = w.local_entries(&a).last().unwrap().clone();
    let a_e2 = a_last["entry"].as_i64().unwrap();
    let v2 = a_last["version"].as_str().unwrap().to_string();
    w.sync(&b);
    let b_e2 = enqueue_remote_version(&w, &b, &ch2, &v2);
    w.sync(&b);

    let cb2 = w.aigit(&b.repo, &["queue", "cancel", &b_e2.to_string(), "--json"]);
    assert_eq!(cb2.code, 0, "{} {}", cb2.out, cb2.err);
    let sq2 = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(sq2.last().unwrap()["state"], "queued", "B 撤回后条目仍留着");

    let ca2 = w.aigit(&a.repo, &["queue", "cancel", &a_e2.to_string(), "--json"]);
    assert_eq!(ca2.code, 0, "{} {}", ca2.out, ca2.err);
    let sq3 = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        sq3.last().unwrap()["state"],
        "canceled",
        "所有请求都撤回后，服务器条目才被取消：{sq3:?}"
    );
    w.server_queue_run();
    assert!(!w.server_landings().contains(&v2));
}

#[test]
fn server_busy_stale_session_and_infra_stay_waiting_for_retry() {
    let w = World::new("f01-transient-retry");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "retry-land")["published"]
        .as_str()
        .unwrap()
        .to_string();
    w.sync(&a);
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);

    let mut m = open_machine(&w, &a);
    let mut link = InjectLink::new(&w);
    for (code, msg) in [
        ("busy", "server busy"),
        ("stale_session", "session expired"),
        ("aigit", "stream broke"),
    ] {
        link.push_reply(
            "enqueue",
            json!({"ok": false, "error": code, "message": msg}),
        );
        m.pass(&mut link).unwrap();
        w.local_queue_run(&a);
        assert_eq!(
            w.local_entries(&a)[0]["state"],
            "waiting",
            "enqueue 遇到 {code} 不得变成本机 rejected：{:?}",
            w.local_entries(&a)
        );
    }
    // 下一轮恢复正常后成功排上并落地。
    m.pass(&mut link).unwrap();
    link.conn.disconnect();
    w.server_queue_run();
    w.sync(&a);
    assert_eq!(w.server_landings(), vec![v1]);
    assert_eq!(w.local_entries(&a)[0]["state"], "landed");

    // 撤回遇到 busy 与 stale_session 也不得变成本机 rejected。
    let l1 = w.main_of(&w.server);
    w.ok(&a.repo, &["revert", &l1, "--no-wait"]);
    w.local_queue_run(&a);
    for (code, msg) in [("busy", "revert busy"), ("stale_session", "revert stale")] {
        link.push_reply(
            "revert",
            json!({"ok": false, "error": code, "message": msg}),
        );
        m.pass(&mut link).unwrap();
        w.local_queue_run(&a);
        assert_eq!(
            w.local_entries(&a).last().unwrap()["state"],
            "waiting",
            "revert 遇到 {code} 不得变成本机 rejected"
        );
    }
    m.pass(&mut link).unwrap();
    link.conn.disconnect();
    w.server_queue_run();
    w.sync(&a);
    assert_eq!(w.local_entries(&a).last().unwrap()["state"], "landed");

    // 服务器 pre-land 报环境故障（detail.infra: true）-> 本机留 waiting，不变成本机 rejected。
    let hook = w.server.join("aigit/hooks/pre-land");
    write_exec(
        &hook,
        "#!/bin/sh\necho '{\"decision\":\"deny\",\"reason\":\"server infra down\",\"infra\":true}'\n",
    );
    w.edit(&a, "f1.txt", 1, "infra-check");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    w.server_queue_run();
    w.sync(&a);
    w.local_queue_run(&a);
    assert_eq!(
        w.local_entries(&a).last().unwrap()["state"],
        "waiting",
        "服务器 detail.infra 故障不得变成本机 rejected：{:?}",
        w.local_entries(&a).last()
    );
}

#[test]
fn online_cancel_errors_distinguish_offline_from_infra_and_server_changed() {
    let w = World::new("f01-cancel-infra");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "cancel-err");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);

    let entry = w.local_entries(&a)[0].clone();
    let mut cancel_in = entry.clone();
    cancel_in["stage"] = json!("cancel");
    let git_a = Git::discover(&a.repo, false).unwrap();

    // 1. 服务器机器号变了（server_changed）-> 返回带 infra:true 的 deny，不得当成断网 pending。
    let mut link = InjectLink::new(&w);
    link.push_reply(
        "hello",
        json!({
            "ok": true,
            "protocol": 1,
            "main": w.main_of(&w.server),
            "server_machine": "deadbeefdeadbeefdeadbeefdeadbeef",
        }),
    );
    let dec = pre_land_cancel_with_link(&git_a, &cancel_in, &mut link).unwrap();
    let val = dec.to_json().expect("server_changed 绝不能放行");
    assert_eq!(
        val["decision"], "deny",
        "server_changed 不能说成断网：{val}"
    );
    assert_eq!(val["infra"], true, "server_changed 应标 infra: true：{val}");

    // 2. duplicate_machine 与 protocol 错误 -> 同样返 deny + infra: true，不报断网。
    for (op_reply, label) in [
        (
            json!({"ok": false, "error": "duplicate_machine", "message": "dup machine"}),
            "duplicate_machine",
        ),
        (
            json!({"ok": true, "protocol": 999, "main": ""}),
            "protocol mismatch",
        ),
    ] {
        link.push_reply("hello", op_reply);
        let d = pre_land_cancel_with_link(&git_a, &cancel_in, &mut link).unwrap();
        let v = d.to_json().expect("不应放行");
        assert_eq!(v["decision"], "deny", "{label} 不得当成断网 pending：{v}");
        assert_eq!(v["infra"], true, "{label} 应标 infra: true：{v}");
    }

    // 3. 本机调不起 aigit 时，`aigit-upstream pre-land`（stage=cancel）必须返 deny + infra: true，绝不放行！
    let out = w
        .cmd(std::path::Path::new(common::UPSTREAM), &a.repo)
        .env("AIGIT_EXE", "/no/such/aigit-binary")
        .args(["pre-land"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(cancel_in.to_string().as_bytes())?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(
        out.status.success(),
        "pre-land 应规范输出 deny+infra JSON：stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parsed: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!("本机调不起 aigit 时绝不能输出空行放行：{e}; stdout={stdout:?}")
    });
    assert_eq!(parsed["decision"], "deny", "{parsed}");
    assert_eq!(parsed["infra"], true, "{parsed}");
}
