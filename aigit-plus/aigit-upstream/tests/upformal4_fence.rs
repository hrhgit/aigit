//! 回归 Lean `upformal4`（`formal/README.md` 第 21、22、23 条）的三处多机同步防线：
//! - 第 21 条：取消一个请求号是最终的；客户端取消发 `cancel {if_request}`，旧连接的晚写（含绕过
//!   会话检查的残留 `aigit request --stream` 子进程）到达服务器也被内核以 `withdrawn` 拒收；
//! - 第 23 条：同一台机器的写操作和 `hello` 换会话由每机写锁串行化，不交错；
//! - 第 22 条：有 `denials` 记录的请求在阶段 B 不再重送，四处判定共用同一函数。

mod common;

use aigit_plugin_kit::fsutil::lock_exclusive;
use aigit_plugin_kit::git::Git;
use aigit_upstream::run::Runner;
use aigit_upstream::server::{ConnSession, Server};
use aigit_upstream::server_state::ServerState;
use common::{World, aigit_bin, write_exec};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

struct ServeProc {
    child: Child,
    stdin: ChildStdin,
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

/// 第 21 条（`late_write_lands_unseen`）：
/// 取消未排到服务器的请求后，即使旧连接/残留子进程把同一 `request_id` 的 `enqueue` 晚送到内核，
/// 也必须被内核以 `withdrawn` 拒收，服务器队里不会出现它，更不会无人知晓地落地。
#[test]
fn counterexample_21_late_write_after_cancel_is_blocked_as_withdrawn() {
    let w = World::new("upformal4-21");
    let a = w.machine("alpha");
    w.sync(&a);
    let mid = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();

    let v1 = w.edit(&a, "f0.txt", 1, "cancel-fence-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    // 先把版本推到服务器，但请求尚未在服务器入队。
    w.sync(&a);

    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e1 = w.local_entries(&a)[0]["entry"].as_i64().unwrap();
    let rid = format!("up/{mid}/{e1}/land/{v1}");

    // 在线取消本机条目：`confirm_cancel_on_link` 必须发 `cancel {if_request}` 永久撤回该请求号。
    let c = w.aigit(&a.repo, &["queue", "cancel", &e1.to_string(), "--json"]);
    assert_eq!(c.code, 0, "在线取消应成功：{} {}", c.out, c.err);
    assert_eq!(w.local_entries(&a)[0]["state"], "canceled");

    // 模拟已过会话检查或旧 `serve` 被杀后残留 `aigit request --stream` 子进程的晚到 `enqueue`：
    // 直接写服务器内核，必须被 `withdrawn` 拒绝、不进队列、不落地。
    let late = w.aigit_in(
        &w.server,
        &["request"],
        Some(
            &json!({
                "op": "enqueue",
                "change": change,
                "version": v1,
                "request_id": rid,
            })
            .to_string(),
        ),
    );
    assert_ne!(
        late.code, 0,
        "第 21 条：已取消请求号的晚到 enqueue 必须被内核拒收：{}",
        late.out
    );
    assert_eq!(late.json["error"], "withdrawn", "{}", late.out);
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"],
        json!([]),
        "服务器队列不得出现已撤回的晚写"
    );
    w.server_queue_run();
    assert!(w.server_landings().is_empty(), "已取消请求绝不能落地");

    // 过渡兼容：服务器上仍留着旧格式请求号 `up/<mid>/<entry>/<ver>` 时，在线取消照样能找到并取消。
    let v2 = w.edit(&a, "f1.txt", 1, "legacy-cancel-v2")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let ch2 = w.change(&a);
    w.sync(&a);
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e2 = w.local_entries(&a).last().unwrap()["entry"]
        .as_i64()
        .unwrap();
    let legacy_rid = format!("up/{mid}/{e2}/{v2}");
    let enq_legacy = w.aigit_in(
        &w.server,
        &["request"],
        Some(
            &json!({
                "op": "enqueue",
                "change": ch2,
                "version": v2,
                "request_id": legacy_rid,
            })
            .to_string(),
        ),
    );
    assert_eq!(enq_legacy.code, 0, "{}", enq_legacy.out);

    let c2 = w.aigit(&a.repo, &["queue", "cancel", &e2.to_string(), "--json"]);
    assert_eq!(c2.code, 0, "旧格式请求号取消应成功：{} {}", c2.out, c2.err);
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["state"],
        "canceled",
        "旧格式请求号对应的服务器条目也必须被取消"
    );
}

fn machine_id_and_site(w: &World, m: &common::Mach) -> (String, String) {
    let mid = w.aigit(&m.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let site = aigit_upstream::identity::client_site(&Git::discover(&m.repo, false).unwrap());
    (mid, site)
}

fn write_pause_enqueue_wrapper(
    w: &World,
    gate: &Path,
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    std::fs::create_dir_all(gate).unwrap();
    let reached = gate.join("reached");
    let go = gate.join("go");
    let wrap = w.root.join("aigit-pause-enqueue");
    write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"request\" ] && [ \"$2\" = \"--stream\" ]; then\n\
               while IFS= read -r line; do\n\
                 case \"$line\" in\n\
                   *'\"op\":\"enqueue\"'*)\n\
                     touch '{reached}'\n\
                     while [ ! -f '{go}' ]; do sleep 0.02; done\n\
                     ;;\n\
                 esac\n\
                 printf '%s\\n' \"$line\" | '{real}' request\n\
               done\n\
               exit 0\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            reached = reached.display(),
            go = go.display(),
            real = aigit_bin().display(),
        ),
    );
    (wrap, reached, go)
}

/// 第 23 条（两进程 `serve` 写锁）：
/// 同一台机器的一次写操作从会话检查到写完全程持有 `<data_dir>/upstream/sessions/<m>.write.lock`，
/// 期间同机新 `hello` 必须阻塞等待，别的机器的 `hello` 与只读请求不互相等。
#[test]
fn counterexample_23_write_lock_serializes_same_machine_write_and_hello() {
    let w = World::new("upformal4-23-lock");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let v1 = w.edit(&a, "f0.txt", 1, "write-lock-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    w.sync(&a);
    w.sync(&b);

    let (alpha_id, alpha_site) = machine_id_and_site(&w, &a);
    let (beta_id, beta_site) = machine_id_and_site(&w, &b);
    let (wrap, reached, go) = write_pause_enqueue_wrapper(&w, &w.root.join("write-lock-gate"));

    let mut serve1 = ServeProc::spawn(&w, &[("AIGIT_EXE", wrap.to_str().unwrap())]);
    let h1 = serve1.rpc(json!({
        "op": "hello",
        "machine": alpha_id,
        "since": null,
        "site": alpha_site,
        "instance": "alpha-inst",
    }));
    assert_eq!(h1["ok"], true, "{h1}");
    let s1 = h1["session"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap()
        .to_string();

    // 线程 1：serve1 发写操作 enqueue，进入门控后持续拿着 alpha 的写锁。
    let t_write = std::thread::spawn(move || {
        let ans = serve1.rpc(json!({
            "op": "enqueue", "change": change, "version": v1, "request_id": "up/lock-test/1",
        }));
        (serve1, ans)
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !reached.exists() {
        assert!(Instant::now() < deadline, "enqueue 未进入暂停门控");
        std::thread::sleep(Duration::from_millis(10));
    }

    // 1. 别的机器（beta）的 hello 与只读请求不互相等，立刻完成。
    let mut serve_beta = ServeProc::spawn(&w, &[]);
    let t0 = Instant::now();
    let hb = serve_beta.rpc(json!({
        "op": "hello", "machine": beta_id, "since": null, "site": beta_site,
    }));
    assert_eq!(hb["ok"], true, "{hb}");
    let rd = serve_beta.rpc(json!({"op": "main"}));
    assert_eq!(rd["ok"], true, "{rd}");
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "别的机器与只读请求不得被 alpha 写锁阻塞：{:?}",
        t0.elapsed()
    );

    // 2. 同一台机器（alpha）的第二个 serve 进程发 hello：必须阻塞直到 serve1 写完放锁。
    let mut serve2 = ServeProc::spawn(&w, &[]);
    let hello2_done = Arc::new(AtomicBool::new(false));
    let hello2_done_bg = Arc::clone(&hello2_done);
    let t_hello2 = std::thread::spawn(move || {
        let ans = serve2.rpc(json!({
            "op": "hello",
            "machine": alpha_id,
            "since": null,
            "site": alpha_site,
            "instance": "alpha-inst",
            "client_alarms": [],
        }));
        hello2_done_bg.store(true, Ordering::SeqCst);
        (serve2, ans)
    });

    std::thread::sleep(Duration::from_millis(250));
    let still_waiting = !hello2_done.load(Ordering::SeqCst);
    // 先写 go 放行子进程，防止断言失败时残留包装脚本。
    std::fs::write(&go, "").unwrap();
    let (_serve1, enq_ans) = t_write.join().unwrap();
    let (_serve2, h2_ans) = t_hello2.join().unwrap();

    assert!(
        still_waiting,
        "第 23 条：同机写操作持写锁期间，新 hello 必须阻塞等待"
    );
    assert_eq!(enq_ans["ok"], true, "{enq_ans}");
    assert_eq!(h2_ans["ok"], true, "{h2_ans}");
    let s2 = h2_ans["session"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap();
    assert_ne!(s2, s1, "hello2 应生成新随机会话号：s1={s1} h2={h2_ans}");
}

fn assert_cloned_session_alarm_clear_rejected(
    w: &World,
    st: &ServerState,
    alpha_id: &str,
    alpha_site: &str,
    apart_key: &str,
) {
    let mut run = Runner::new(&w.server);
    run.envs = w.env.clone();
    run.exe = Some(aigit_bin().into());
    let srv = Server::open_with(&w.server, run).unwrap();
    let mut sess_old = ConnSession::default();
    let h_old = srv.handle_in_session(
        &mut sess_old,
        &json!({"op": "hello", "machine": alpha_id, "since": null, "site": alpha_site}),
    );
    assert_eq!(h_old["ok"], true, "{h_old}");
    let mut cloned_old = sess_old.clone();
    sess_old.disconnect();

    let mut sess_new = ConnSession::default();
    let h_new = srv.handle_in_session(
        &mut sess_new,
        &json!({"op": "hello", "machine": alpha_id, "since": null, "site": alpha_site}),
    );
    assert_eq!(h_new["ok"], true, "{h_new}");
    st.alarm(apart_key, "new apart after hello", aigit_plugin_kit::now())
        .unwrap();

    let replay = srv.handle_in_session(
        &mut cloned_old,
        &json!({"op": "client_alarms", "machine": alpha_id, "client_alarms": []}),
    );
    assert_eq!(replay["ok"], false, "{replay}");
    assert_eq!(replay["error"], "stale_session", "{replay}");
    assert!(
        st.alarms().unwrap().iter().any(|(k, _, _)| k == apart_key),
        "克隆旧会话重放 client_alarms: [] 不得抹掉 {apart_key}"
    );
}

/// 第 23 条（`alarm_clear_wipes_new_alarm`）：
/// 清警报的 `client_alarms: []` 也受每机写锁保护：持锁期间同机换了会话并新报了 `apart:<m>`，
/// 晚到的 `client_alarms: []` 拿到写锁后在检查会话时被 `stale_session` 拒掉，不得抹掉 `apart:<m>`；
/// 克隆旧 `ConnSession` 重放同样被拒且保留 `apart:<m>`。
#[test]
fn counterexample_23_alarm_clear_waits_on_write_lock_and_cannot_wipe_new_apart() {
    let w = World::new("upformal4-23-alarm");
    let a = w.machine("alpha");
    w.sync(&a);
    let (alpha_id, alpha_site) = machine_id_and_site(&w, &a);

    let mut serve1 = ServeProc::spawn(&w, &[]);
    let h1 = serve1.rpc(json!({
        "op": "hello", "machine": alpha_id, "since": null, "site": alpha_site,
    }));
    assert_eq!(h1["ok"], true, "{h1}");

    let write_lock_path = w
        .server
        .join("aigit/upstream/sessions")
        .join(format!("{alpha_id}.write.lock"));
    let lock = lock_exclusive(&write_lock_path).unwrap();

    let clear_done = Arc::new(AtomicBool::new(false));
    let clear_done_bg = Arc::clone(&clear_done);
    let mid_bg = alpha_id.clone();
    let site_bg = alpha_site.clone();
    let t_clear = std::thread::spawn(move || {
        let ans = serve1.rpc(json!({
            "op": "client_alarms", "machine": mid_bg, "site": site_bg, "client_alarms": [],
        }));
        clear_done_bg.store(true, Ordering::SeqCst);
        (serve1, ans)
    });

    std::thread::sleep(Duration::from_millis(200));
    let blocked = !clear_done.load(Ordering::SeqCst);
    let st = ServerState::open(&w.server.join("aigit")).unwrap();
    st.next_session(&alpha_id, "").unwrap();
    let apart_key = format!("apart:{alpha_id}");
    st.alarm(&apart_key, "pushed commit rewound", aigit_plugin_kit::now())
        .unwrap();
    drop(lock);

    let (serve1, clear_ans) = t_clear.join().unwrap();
    drop(serve1);
    assert!(
        blocked,
        "第 23 条：client_alarms 写操作必须先拿每机写锁再检查会话与写库"
    );
    assert_eq!(clear_ans["ok"], false, "{clear_ans}");
    assert_eq!(clear_ans["error"], "stale_session", "{clear_ans}");
    assert!(
        st.alarms().unwrap().iter().any(|(k, _, _)| k == &apart_key),
        "晚到的 client_alarms: [] 不得抹掉新报的 {apart_key}"
    );
    assert_cloned_session_alarm_clear_rejected(&w, &st, &alpha_id, &alpha_site, &apart_key);
}
