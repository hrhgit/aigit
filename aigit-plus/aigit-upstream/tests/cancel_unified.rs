//! 回归统一取消与锁顺序（S3–S11、M5、M6、F-01）：
//! - S3：持有 `pass.lock` 时 `pre-land(stage="cancel")` 非阻塞立刻返回 `cancel_pending`（无 AB-BA 死锁）；
//! - M5：记有 `want_cancel` 的请求在重问 `pre-land(land)` 时答 `Pending` 绝不 `Deny`；
//! - S5：原位换版竞争下，过时 `v1` 取消不碰 `v2`，旧 `v1` 在服务器残留时同步自动取消；
//! - S6 / F-01：取消改用 `if_request` 条件取消（不再发随机 `request_id`）；
//! - S8 / S11：多钩子本机 `rejected`（无论是否记有 `want_cancel`）同步仍取消服务器排队项；
//! - S9 / M6：本机中心出错时 `pre-land(cancel)` 返 `InfraDeny` 且 `want_cancel` 不静默丢失；
//! - S10 / F-01：服务器返回 `cancel_pending`/`cancel_refused`/`landing` 不拖垮同步，
//!   异步遇到 `landing` 与 `landed` 统一记 `cancel_late:<rid>` 并清掉 `want_cancel`；
//! - S11：误删 `remote` 仍留 `landHere false` 时保持挂起保护，卸载后才放行。

mod common;

use aigit_plugin_kit::git::Git;
use aigit_upstream::land::{Decision, pre_land, pre_land_cancel_with_link};
use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::local::State;
use aigit_upstream::machine::Machine;
use aigit_upstream::run::Runner;
use aigit_upstream::server::{ConnSession, Server};
use common::{World, write_exec};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

struct InterceptLink {
    server: Server,
    conn: ConnSession,
    cancel_reqs: Vec<Value>,
    override_entry_state: Option<(i64, &'static str)>,
    override_cancel_reply: Option<Value>,
}

impl InterceptLink {
    fn new(w: &World) -> Self {
        let mut run = Runner::new(&w.server);
        run.envs = w.env.clone();
        run.exe = Some(common::aigit_bin().into());
        let server = Server::open_with(&w.server, run).unwrap();
        Self {
            server,
            conn: ConnSession::default(),
            cancel_reqs: vec![],
            override_entry_state: None,
            override_cancel_reply: None,
        }
    }
}

impl Link for InterceptLink {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        if req["op"] == "cancel" {
            self.cancel_reqs.push(req.clone());
            if let Some(reply) = self.override_cancel_reply.clone() {
                return Ok(reply);
            }
            if let Some((target_id, forced_state)) = self.override_entry_state
                && forced_state == "landing"
            {
                // 模拟服务器条目正处于 landing 状态时内核对 cancel {if_request} 的真实回答：
                // `commit_cancel_entry_for_request` 见 `!UNSTARTED` 原样返该条目且 `withdrawn: false`。
                let mut e = self
                    .server
                    .handle_in_session(&mut self.conn, &json!({"op": "entry", "entry": target_id}));
                e["state"] = json!("landing");
                e["withdrawn"] = json!(false);
                e["queued"] = json!(true);
                return Ok(e);
            }
        }
        let mut ans = self.server.handle_in_session(&mut self.conn, &req);
        if let Some((target_id, forced_state)) = self.override_entry_state
            && ans["ok"] == true
        {
            if req["op"] == "entry" && ans["entry"].as_i64() == Some(target_id) {
                ans["state"] = json!(forced_state);
            } else if req["op"] == "queue"
                && let Some(entries) = ans["entries"].as_array_mut()
            {
                for e in entries {
                    if e["entry"].as_i64() == Some(target_id) {
                        e["state"] = json!(forced_state);
                    }
                }
            }
        }
        Ok(ans)
    }

    fn pushes(&mut self) -> Vec<Value> {
        vec![]
    }

    fn fetch(&mut self, _refspecs: &[String]) -> LinkResult<()> {
        Ok(())
    }

    fn push(&mut self, _refspecs: &[String]) -> LinkResult<()> {
        Ok(())
    }
}

/// 回归 S3 & M5：持锁不死锁、重问带 `want_cancel` 的条目答 `Pending` 不误拒。
#[test]
fn nonblocking_cancel_breaks_deadlock_preserves_server_entry_and_uses_canceling() {
    let w = World::new("cancel-s3-s4-m5");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "lock-held");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    let e1 = w.local_entries(&a)[0]["entry"].as_i64().unwrap();

    // 1. S3：模拟同步持着 pass.lock -> `aigit queue cancel` 立刻返回 cancel_pending，绝不阻塞。
    let git_a = Git::discover(&a.repo, false).unwrap();
    let lock_file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(git_a.data_dir.join("upstream/pass.lock"))
        .unwrap();
    lock_file.lock().unwrap();
    let t0 = Instant::now();
    let r = w.aigit(&a.repo, &["queue", "cancel", &e1.to_string(), "--json"]);
    let elapsed = t0.elapsed();
    drop(lock_file);
    assert_ne!(r.code, 0, "持锁时应返回 cancel_pending：{}", r.out);
    assert_eq!(r.json["error"], "cancel_pending", "{}", r.out);
    assert!(
        elapsed < Duration::from_secs(5),
        "S3: 抢不到 pass.lock 时必须立刻返回，不得阻塞死锁（耗时 {elapsed:?}）"
    );

    // 2. M5：记有 want_cancel 时被内核重问 pre-land(land) 必须答 Pending，绝不 Deny 把取消变 rejected。
    let e1_json = w.local_entries(&a)[0].clone();
    let reask_in = json!({
        "stage": "land",
        "entry": e1,
        "change": {"id": e1_json["change"]},
        "version": e1_json["version"],
        "attempt": 2,
    });
    assert!(
        matches!(
            pre_land(&git_a, &reask_in).unwrap(),
            Decision::Pending { .. }
        ),
        "M5: 带 want_cancel 的条目被重问时不得返回 Deny"
    );

    w.sync(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "canceled");
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["state"],
        "canceled"
    );
}

/// 回归 S5 + W22：
/// - 联网原位换版时内核先问 `stage: "cancel"`，服务器旧 `v1` 当场取消；
/// - 过时 `v1` 取消输入撞上核心已换成 `v2` 时拒绝不碰 `v2`；
/// - 即使服务器残留旧 `v1` 活跃请求，同步对账也会按前缀自动取消旧 `v1`；
/// - 旧 `v1` 在服务器无法取消（如断网）时，原位换版被内核以 `held`（退出码 2）拦下。
#[test]
fn in_place_replace_cancel_never_kills_newer_version_and_cancels_superseded_old() {
    let w = World::new("cancel-s5");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "v1");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    let e1_v1 = w.local_entries(&a)[0].clone();
    let entry_id = e1_v1["entry"].as_i64().unwrap();
    let v1 = e1_v1["version"].as_str().unwrap().to_string();

    // 断网时旧 v1 无法向服务器确认撤单 -> 内核以 `held`（退出码 2）拒绝对旧条目原位换版。
    let good_url = w.git(&a.repo, &["config", "remote.origin.url"]);
    w.git(
        &a.repo,
        &["config", "remote.origin.url", "/no/such/server/path.git"],
    );
    w.edit(&a, "f0.txt", 2, "v2");
    let held = w.aigit(&a.wt, &["land", "--no-wait", "--json"]);
    assert_eq!(held.code, 2, "{} {}", held.out, held.err);
    assert_eq!(held.json["error"], "held", "{}", held.out);
    assert_eq!(held.json["data"]["by"], "upstream", "{}", held.out);
    assert_eq!(w.local_entries(&a)[0]["version"], v1);

    // 恢复连网：内核先问 `stage: "cancel"`，aigit-upstream 当场取消服务器旧 v1 并放行原位换版。
    w.git(&a.repo, &["config", "remote.origin.url", &good_url]);
    w.ok(&a.wt, &["land", "--no-wait"]);
    let e1_v2 = w.local_entries(&a)[0].clone();
    let v2 = e1_v2["version"].as_str().unwrap().to_string();
    assert_ne!(v1, v2);
    assert_eq!(e1_v2["entry"].as_i64(), Some(entry_id));
    let srv_q = w.ok(&w.server, &["queue", "ls", "--all"]);
    assert_eq!(
        srv_q["entries"][0]["state"], "canceled",
        "W22: 联网原位换版应经 stage:cancel 当场取消服务器旧 v1：{srv_q}"
    );

    let git_a = Git::discover(&a.repo, false).unwrap();

    // 场景 1：过时的 v1 取消输入撞上核心已换成 v2 -> 拒绝，绝不碰 v2！
    let mut stale_v1_cancel = e1_v1.clone();
    stale_v1_cancel["stage"] = json!("cancel");
    let mut link = InterceptLink::new(&w);
    let dec = pre_land_cancel_with_link(&git_a, &stale_v1_cancel, &mut link).unwrap();
    assert!(
        matches!(dec, Decision::Deny(_)),
        "S5: 过时 v1 取消输入必须被拒绝：{dec:?}"
    );
    assert!(
        link.cancel_reqs.is_empty(),
        "S5: 过时取消不得向服务器发 cancel"
    );

    // 场景 2：新版 v2 尚未送往服务器前直接取消 -> 放行；即便服务器上另有一条本机孤立旧请求，同步照常取消。
    let mut v2_cancel = e1_v2.clone();
    v2_cancel["stage"] = json!("cancel");
    assert_eq!(
        pre_land_cancel_with_link(&git_a, &v2_cancel, &mut link).unwrap(),
        Decision::Allow,
        "S5: 新版 v2 在送出前取消应放行"
    );
    // 结束进程内模拟连接，释放服务器端活跃会话锁后再起真实 `w.sync`。
    drop(link);
    let cancel_v2 = w.aigit(
        &a.repo,
        &["queue", "cancel", &entry_id.to_string(), "--json"],
    );
    assert_eq!(cancel_v2.code, 0, "{} {}", cancel_v2.out, cancel_v2.err);
    assert_eq!(cancel_v2.json["state"], "canceled");

    // 往服务器塞入一条孤立的本机旧请求（模拟换版竞态下残留的旧排队项），同步应按前缀自动取消。
    let mid = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let orphan_rid = format!("up/{mid}/99/land/{v1}");
    let enq = w.aigit_in(
        &w.server,
        &["request"],
        Some(
            &json!({
                "op": "enqueue",
                "change": e1_v1["change"],
                "version": v1,
                "request_id": orphan_rid,
            })
            .to_string(),
        ),
    );
    assert_eq!(enq.code, 0, "{} {}", enq.out, enq.err);
    w.sync(&a);
    let srv_q = w.ok(&w.server, &["queue", "ls", "--all"]);
    assert!(
        srv_q["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["state"] == "canceled"),
        "孤立旧请求必须在同步时取消：{srv_q}"
    );
}

/// 回归 S6/F-01、S10、M6：条件取消带 `if_request` 且不发随机 `request_id`；
/// `cancel_pending`/`cancel_refused` 隔离不拖垮同步；异步遇到 `landing` 与 `landed` 统一记 `cancel_late`。
#[test]
fn fresh_cancel_rids_isolate_server_refusals_and_defer_landing_alarm() {
    let w = World::new("cancel-s6-s10-m6");
    let b = w.machine("beta");
    w.edit(&b, "f1.txt", 1, "s6-s10-m6");
    w.ok(&b.wt, &["land", "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);
    let b_entry = w.local_entries(&b).last().unwrap().clone();
    let b_id = b_entry["entry"].as_i64().unwrap();
    let b_ver = b_entry["version"].as_str().unwrap().to_string();
    let git_b = Git::discover(&b.repo, false).unwrap();
    let srv_e = w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["entry"]
        .as_i64()
        .unwrap();
    let mid = w.aigit(&b.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let expected_rid = format!("up/{mid}/{b_id}/land/{b_ver}");
    let mut b_cancel_in = b_entry.clone();
    b_cancel_in["stage"] = json!("cancel");

    let mut link = InterceptLink::new(&w);
    link.override_cancel_reply = Some(json!({
        "ok": false, "error": "cancel_pending", "message": "upstream busy"
    }));
    let d1 = pre_land_cancel_with_link(&git_b, &b_cancel_in, &mut link).unwrap();
    assert!(matches!(d1, Decision::Pending { .. }), "{d1:?}");

    let mut mb = Machine::from_git(git_b.clone()).unwrap();
    mb.run.envs = w.env.clone();
    mb.run.exe = Some(common::aigit_bin().into());
    assert!(
        mb.pass(&mut link).is_ok(),
        "S10: cancel_pending 不得拖垮同步"
    );
    assert!(
        link.cancel_reqs.len() >= 2,
        "d1={d1:?} reqs={:?}",
        link.cancel_reqs
    );
    for req in &link.cancel_reqs {
        assert_eq!(
            req["if_request"].as_str(),
            Some(expected_rid.as_str()),
            "F-01: 条件取消必须带精确 if_request：{req}"
        );
        assert!(
            req.get("request_id").is_none(),
            "F-01: 取消不再生成随机 request_id：{req}"
        );
    }

    // F-01 统一结果映射（第一节第 6 条）：异步取消遇服务器 `landing` 视为取消晚了，记 `cancel_late:<rid>` 并清 want_cancel。
    link.override_cancel_reply = None;
    link.override_entry_state = Some((srv_e, "landing"));
    assert!(mb.pass(&mut link).is_ok());
    let alarm_key = format!("cancel_late:{expected_rid}");
    assert!(
        mb.state.has_alarm(&alarm_key).unwrap(),
        "F-01: 服务器处于 landing 时异步取消应记 {alarm_key}：{:?}",
        mb.state.alarms().unwrap()
    );
    assert!(!mb.state.has_want_cancel(&expected_rid).unwrap());

    // S10：服务器返回 cancel_refused 时记录 cancel_late 警报并清 want_cancel，整轮同步仍成功。
    mb.state.clear_alarm(&alarm_key).unwrap();
    mb.state.note_want_cancel(&expected_rid).unwrap();
    link.override_entry_state = None;
    link.override_cancel_reply = Some(json!({
        "ok": false, "error": "cancel_refused", "message": "server hook refused"
    }));
    assert!(
        mb.pass(&mut link).is_ok(),
        "S10: cancel_refused 不得拖垮同步"
    );
    assert!(mb.state.has_alarm(&alarm_key).unwrap());
    assert!(!mb.state.has_want_cancel(&expected_rid).unwrap());
    assert_eq!(w.local_entries(&b).last().unwrap()["state"], "waiting");
}

fn install_localguard(w: &World, repo: &std::path::Path) -> (std::path::PathBuf, String) {
    let extra_deny = w.root.join("extra-deny");
    let extra_bin = w.root.join("extra-bin");
    std::fs::create_dir_all(&extra_bin).unwrap();
    write_exec(
        extra_bin.join("aigit-localguard"),
        &format!(
            "#!/bin/sh\nif [ -f '{}' ]; then echo '{{\"decision\":\"deny\",\"reason\":\"localguard denied\"}}'; fi\n",
            extra_deny.display()
        ),
    );
    let orig_pre = w.git(repo, &["config", "--get-all", "aigit.preLand"]);
    w.git(repo, &["config", "--unset-all", "aigit.preLand"]);
    w.git(repo, &["config", "--add", "aigit.preLand", "localguard"]);
    for line in orig_pre.lines() {
        w.git(repo, &["config", "--add", "aigit.preLand", line.trim()]);
    }
    let base_path = w
        .env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    (extra_deny, format!("{}:{base_path}", extra_bin.display()))
}

fn check_missing_remote_guards(w: &World, repo: &std::path::Path, git_a: &Git) {
    let ch = "a".repeat(32);
    w.git(repo, &["config", "--unset", "aigit-upstream.remote"]);
    let dec_land = pre_land(
        git_a,
        &json!({"stage": "land", "entry": 556, "change": {"id": ch}, "version": "v556"}),
    )
    .unwrap();
    assert!(
        matches!(
            dec_land,
            Decision::Pending {
                ask_cancel: true,
                auto: false,
                ..
            }
        ),
        "S11: 误删 remote 仍设 landHere false 时应保留 ask_cancel=true：{dec_land:?}"
    );
    let dec_cancel = pre_land(
        git_a,
        &json!({"stage": "cancel", "entry": 556, "change": ch, "version": "v556"}),
    )
    .unwrap();
    assert!(
        matches!(dec_cancel, Decision::Pending { .. }),
        "S11: 误删 remote 仍设 landHere false 时取消不得谎报放行：{dec_cancel:?}"
    );
    w.ok(repo, &["upstream", "uninstall"]);
    let dec_after = pre_land(
        git_a,
        &json!({"stage": "land", "entry": 557, "change": {"id": ch}, "version": "v557"}),
    )
    .unwrap();
    assert_eq!(dec_after, Decision::Allow, "卸载后无 remote 应照常放行");
}

/// 回归 S8、S9、S11（插件侧）、M6：
/// - S8/S11：多钩子本机 `rejected`（无论是否记有 `want_cancel`）仍取消服务器排队项；
/// - S9/M6：本机中心暂时出错时 `pass` 报错不静默丢 `want_cancel`，`pre-land(cancel)` 返 `InfraDeny`；
/// - S11：误删 `remote` 且仍设 `aigit.landHere false` 时保持挂起保护，卸载后放行。
#[test]
fn local_rejected_cancels_server_entry_and_missing_local_or_machine_id_is_safe() {
    let w = World::new("cancel-s8-s9-s11-m6");
    let a = w.machine("alpha");
    let git_a = Git::discover(&a.repo, false).unwrap();
    let (extra_deny, joined_path) = install_localguard(&w, &a.repo);
    let run_q = |args: &[&str]| {
        let out = w
            .cmd(common::aigit_bin(), &a.repo)
            .env("PATH", &joined_path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "aigit {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // 1. S8：记有 want_cancel 后本机变 rejected -> 仍取消服务器排队项。
    w.edit(&a, "f0.txt", 1, "s8-case");
    w.ok(&a.wt, &["land", "--no-wait"]);
    run_q(&["queue", "run", "--json"]);
    w.sync(&a);
    let mid = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let e1 = w.local_entries(&a)[0].clone();
    let e1_id = e1["entry"].as_i64().unwrap();
    let e1_ver = e1["version"].as_str().unwrap().to_string();
    State::open(&git_a.data_dir)
        .unwrap()
        .note_want_cancel(&format!("up/{mid}/{e1_id}/land/{e1_ver}"))
        .unwrap();
    std::fs::write(&extra_deny, "1").unwrap();
    run_q(&["queue", "retry", &e1_id.to_string(), "--json"]);
    run_q(&["queue", "run", "--json"]);
    assert_eq!(w.local_entries(&a)[0]["state"], "rejected");
    w.sync(&a);
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["state"],
        "canceled"
    );

    // 2. S11：已送服务器的条目被他钩子拒绝 -> 同步仍取消服务器排队项。
    std::fs::remove_file(&extra_deny).unwrap();
    w.edit(&a, "f1.txt", 1, "s11-case");
    w.ok(&a.wt, &["land", "--no-wait"]);
    run_q(&["queue", "run", "--json"]);
    w.sync(&a);
    let e2_id = w.local_entries(&a).last().unwrap()["entry"]
        .as_i64()
        .unwrap();
    std::fs::write(&extra_deny, "1").unwrap();
    run_q(&["queue", "retry", &e2_id.to_string(), "--json"]);
    run_q(&["queue", "run", "--json"]);
    assert_eq!(w.local_entries(&a).last().unwrap()["state"], "rejected");
    w.sync(&a);
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"][1]["state"],
        "canceled"
    );

    // 3. S9：指向无效目录模拟本机中心暂时出错，pass 报错且 want_cancel 保留不丢。
    let mut m_broken = Machine::from_git(git_a.clone()).unwrap();
    m_broken.run = Runner::new(&w.root.join("no-such-dir"));
    let wc_rid = format!("up/{mid}/554/land/v554");
    m_broken.state.note_want_cancel(&wc_rid).unwrap();
    let mut link = InterceptLink::new(&w);
    assert!(m_broken.pass(&mut link).is_err());
    assert!(
        State::open_readonly(&git_a.data_dir)
            .unwrap()
            .unwrap()
            .has_want_cancel(&wc_rid)
            .unwrap()
    );
    m_broken.state.clear_want_cancel(&wc_rid).unwrap();

    // 4. S11：误删 remote 且仍设 aigit.landHere false 时保持挂起保护，卸载后放行。
    check_missing_remote_guards(&w, &a.repo, &git_a);
}

fn run_pre_land_raw(
    w: &World,
    repo: &std::path::Path,
    extra_env: &[(&str, &str)],
    input: &Value,
) -> (i32, Value) {
    let mut cmd = w.cmd(std::path::Path::new(common::UPSTREAM), repo);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd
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
                .write_all(input.to_string().as_bytes())?;
            child.wait_with_output()
        })
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parsed = if stdout.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("bad json {stdout:?}: {e}"))
    };
    (out.status.code().unwrap_or(-1), parsed)
}

#[test]
fn pre_land_land_uses_input_machine_and_returns_infra_deny_when_fallback_fails() {
    let w = World::new("preland-machine-infra");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "m-in");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    let e1 = w.local_entries(&a)[0].clone();
    let e1_id = e1["entry"].as_i64().unwrap();
    let ver = e1["version"].as_str().unwrap().to_string();
    let mid = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let git_a = Git::discover(&a.repo, false).unwrap();
    State::open(&git_a.data_dir)
        .unwrap()
        .set_denial(&format!("up/{mid}/{e1_id}/land/{ver}"), "server denied")
        .unwrap();

    // 1. 新内核输入带 `machine`：即使 AIGIT_EXE 不可用也不起子进程，直接命中 denials 返 deny（非 infra）。
    let with_machine = json!({
        "stage": "land",
        "machine": mid,
        "entry": e1_id,
        "change": {"id": e1["change"]},
        "version": ver,
    });
    let (code, reply) = run_pre_land_raw(
        &w,
        &a.repo,
        &[("AIGIT_EXE", "/no/such/aigit-binary")],
        &with_machine,
    );
    assert_eq!(code, 0, "{reply}");
    assert_eq!(reply["decision"], "deny", "{reply}");
    assert_ne!(reply["infra"], true, "{reply}");
    assert_eq!(reply["reason"], "server denied", "{reply}");

    // 2. 旧内核输入缺 `machine` 且读取失败：`stage: "land"` 与 `stage: "cancel"` 统一答 InfraDeny。
    let without_machine = json!({
        "stage": "land",
        "entry": e1_id,
        "change": {"id": e1["change"]},
        "version": ver,
    });
    let (code_fail, reply_fail) = run_pre_land_raw(
        &w,
        &a.repo,
        &[("AIGIT_EXE", "/no/such/aigit-binary")],
        &without_machine,
    );
    assert_eq!(code_fail, 0, "{reply_fail}");
    assert_eq!(reply_fail["decision"], "deny", "{reply_fail}");
    assert_eq!(
        reply_fail["infra"], true,
        "缺 machine 且 op:main 失败时 land 阶段必须统一答 InfraDeny：{reply_fail}"
    );

    // 3. 旧内核输入缺 `machine` 但本机 aigit 正常：compat 回退读 op:main，仍命中 denials。
    let (code_ok, reply_ok) = run_pre_land_raw(&w, &a.repo, &[], &without_machine);
    assert_eq!(code_ok, 0, "{reply_ok}");
    assert_eq!(reply_ok["decision"], "deny", "{reply_ok}");
    assert_ne!(reply_ok["infra"], true, "{reply_ok}");
}
