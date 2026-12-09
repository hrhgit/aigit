//! 回归统一取消状态机与锁顺序（S3–S11、M5、M6）：
//! - S3：持有 `pass.lock` 时 `pre-land(stage="cancel")` 非阻塞立刻返回 `cancel_pending`（无 AB-BA 死锁）；
//! - S4：`finish_send` 撞上并发 `cancel_pending` 时补写 `server_entry` 不丢号；
//! - S5：原位换版竞争下，过时 `v1` 取消不碰 `v2`，刚换版未 `pre-land(land)` 即取消 `v2` 时把 `v1` 送进 `superseded`；
//! - S6：每次向服务器发 `op:"cancel"` 使用唯一 `request_id`；
//! - S7：他机同版本合单时取消被明确拒绝（同步）或记 `cancel_late`（异步），绝不谎报已取消；
//! - S8：`cancel_pending` 本机变 `rejected` 仍取消服务器排队项，防止泄漏落地；
//! - S9：`process_cancel_pending` 遇到本机瞬时错误时跳过重试，不静默写成 `canceled`；
//! - S10：服务器返回 `cancel_refused`/`cancel_pending` 不拖垮整轮同步；
//! - S11（插件侧）：删 `remote` 后仍拒绝取消已 `settling`/`landed` 行；多钩子本机 `rejected` 时转发取消服务器项；
//! - M5：`new` 取消先进 `canceling` 而非直接 `canceled`，崩溃后 `reask` 答 `pending` 不误判为 `rejected`；
//! - M6：缺 `machine_id` 报错不假取消；服务器 `landing` 态不提前记假 `cancel_late`。

mod common;

use aigit_plugin_kit::git::Git;
use aigit_upstream::land::{Decision, pre_land, pre_land_cancel_with_link};
use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::local::{Ask, State};
use aigit_upstream::machine::Machine;
use aigit_upstream::run::Runner;
use aigit_upstream::server::{ConnSession, Server};
use aigit_upstream::up::CancelServerOutcome;
use common::{World, write_exec};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::{Duration, Instant};

struct InterceptLink {
    server: Server,
    session: ConnSession,
    cancel_rids: Vec<String>,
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
            session: ConnSession::default(),
            cancel_rids: vec![],
            override_entry_state: None,
            override_cancel_reply: None,
        }
    }
}

impl Link for InterceptLink {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        if req["op"] == "cancel" {
            if let Some(rid) = req["request_id"].as_str() {
                self.cancel_rids.push(rid.to_string());
            }
            if let Some(reply) = self.override_cancel_reply.clone() {
                return Ok(reply);
            }
        }
        let mut ans = self.server.handle_in_session(&mut self.session, &req);
        if req["op"] == "entry"
            && let Some((target_id, forced_state)) = self.override_entry_state
            && req["entry"].as_i64() == Some(target_id)
            && ans["ok"] == true
        {
            ans["state"] = json!(forced_state);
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

/// 回归 S3 & S4 & M5：持锁不死锁、并发补写 `server_entry`、`new` 迁 `canceling` 防重问误拒。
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

    w.sync(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "canceled");
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["state"],
        "canceled"
    );

    // 2. S4：并发 cancel 把 sending 标成 cancel_pending 后，finish_send 补写 server_entry 不丢失。
    let st = State::open(&git_a.data_dir).unwrap();
    let ch = "c".repeat(32);
    st.ask(Ask {
        entry: 99,
        change: &ch,
        version: "v99",
        reverts: "",
        rollback_to: "",
        who: "",
    })
    .unwrap();
    assert!(
        st.move_request(99, "v99", "new", "sending", None, "")
            .unwrap()
    );
    st.mark_cancel_pending_exact(Ask {
        entry: 99,
        change: &ch,
        version: "v99",
        reverts: "",
        rollback_to: "",
        who: "",
    })
    .unwrap()
    .unwrap();
    assert!(
        !st.move_request(99, "v99", "sending", "sent", Some(777), "")
            .unwrap()
    );
    assert!(
        st.set_server_entry_if_cancel_pending(99, "v99", Some(777))
            .unwrap()
    );
    let row99 = st.request(99).unwrap().unwrap();
    assert_eq!(row99.state, "cancel_pending");
    assert_eq!(row99.server_entry, Some(777));
    drop(st);

    // 3. M5：`new` 走 pre-land(cancel) 迁到 `canceling`；重问 pre-land(land) 必须答 Pending，绝不 Deny。
    w.edit(&a, "f0.txt", 2, "m5-unsent");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e2 = w.local_entries(&a).last().unwrap().clone();
    let e2_id = e2["entry"].as_i64().unwrap();
    let mut cancel_in = e2.clone();
    cancel_in["stage"] = json!("cancel");
    assert_eq!(pre_land(&git_a, &cancel_in).unwrap(), Decision::Allow);
    let st = State::open_readonly(&git_a.data_dir).unwrap().unwrap();
    assert_eq!(
        st.request(e2_id).unwrap().unwrap().state,
        "canceling",
        "M5: new 放行取消应先记为 canceling"
    );
    drop(st);
    let reask_in = json!({
        "stage": "land",
        "entry": e2_id,
        "change": {"id": e2["change"]},
        "version": e2["version"],
        "attempt": 2,
    });
    assert!(
        matches!(
            pre_land(&git_a, &reask_in).unwrap(),
            Decision::Pending { .. }
        ),
        "M5: canceling 被重问时不得返回 Deny 把取消变成 rejected"
    );
    w.sync(&a);
    assert_eq!(w.local_entries(&a).last().unwrap()["state"], "canceled");
}

/// 回归 S5 + W22：
/// - 联网原位换版时内核先问 `stage: "cancel"`，服务器旧 `v1` 当场取消；
/// - 过时 `v1` 取消输入撞上核心已换成 `v2` 时拒绝不碰 `v2`；
/// - 若 `state.db` 仍留着 `sent` 旧 `v1` 且内核已换成 `v2`（例如旧内核/竞态），
///   `handle_cancel_target_mismatch` 放行 `v2` 并把旧 `v1` 送进 `superseded`；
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
        link.cancel_rids.is_empty(),
        "S5: 过时取消不得向服务器发 cancel"
    );

    // 场景 2：模拟 state.db 仍保留旧 v1(sent)（如竞态或旧内核）而内核已换成 v2，
    // 直接走 pre-land(cancel) -> handle_cancel_target_mismatch 放行 v2 并把旧 v1 送进 superseded。
    {
        let st = State::open(&git_a.data_dir).unwrap();
        st.move_request(entry_id, &v1, "canceling", "sent", None, "")
            .unwrap();
    }
    let mut v2_cancel = e1_v2.clone();
    v2_cancel["stage"] = json!("cancel");
    assert_eq!(
        pre_land_cancel_with_link(&git_a, &v2_cancel, &mut link).unwrap(),
        Decision::Allow,
        "S5: 新版 v2 在 pre-land(land) 前取消应放行"
    );
    let cancel_v2 = w.aigit(
        &a.repo,
        &["queue", "cancel", &entry_id.to_string(), "--json"],
    );
    assert_eq!(cancel_v2.code, 0, "{} {}", cancel_v2.out, cancel_v2.err);
    assert_eq!(cancel_v2.json["state"], "canceled");
    let st = State::open_readonly(&git_a.data_dir).unwrap().unwrap();
    assert!(
        st.superseded().unwrap().iter().any(|s| s.version == v1),
        "S5: 被替换的旧 v1 必须记进 superseded"
    );
    drop(st);
    w.sync(&a);
    let srv_q = w.ok(&w.server, &["queue", "ls", "--all"]);
    assert_eq!(srv_q["entries"][0]["state"], "canceled", "{srv_q}");
}

/// 回归 S6、S10、M6：唯一 `request_id`、`cancel_pending`/`cancel_refused` 隔离、`landing` 不写假 `cancel_late`。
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
    let srv_e = State::open_readonly(&git_b.data_dir)
        .unwrap()
        .unwrap()
        .request(b_id)
        .unwrap()
        .unwrap()
        .server_entry
        .unwrap();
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
        link.cancel_rids.len() >= 2,
        "d1={d1:?} rids={:?} row={:?}",
        link.cancel_rids,
        mb.state.request(b_id)
    );
    let uniq: HashSet<&String> = link.cancel_rids.iter().collect();
    assert_eq!(
        uniq.len(),
        link.cancel_rids.len(),
        "S6: 每次取消重试必须生成新的唯一 request_id：{:?}",
        link.cancel_rids
    );

    // M6：服务器条目处于 `landing` 时，异步同步保留 cancel_pending 且绝不提前记假 cancel_late！
    link.override_cancel_reply = None;
    link.override_entry_state = Some((srv_e, "landing"));
    assert!(mb.pass(&mut link).is_ok());
    assert_eq!(
        mb.state.request(b_id).unwrap().unwrap().state,
        "cancel_pending"
    );
    assert!(
        !mb.state
            .alarms()
            .unwrap()
            .iter()
            .any(|(k, _, _)| k.starts_with("cancel_late:")),
        "M6: 服务器还在 landing 时不得提前写假 cancel_late"
    );

    // S10：服务器返回 cancel_refused 时记录告警并回退到 sent，整轮同步仍成功。
    link.override_entry_state = None;
    link.override_cancel_reply = Some(json!({
        "ok": false, "error": "cancel_refused", "message": "server hook refused"
    }));
    assert!(
        mb.pass(&mut link).is_ok(),
        "S10: cancel_refused 不得拖垮同步"
    );
    let row = mb.state.request(b_id).unwrap().unwrap();
    assert_eq!(row.state, "sent");
    assert_eq!(row.version, b_ver);
}

/// 回归 S8、S9、S11（插件侧）、M6（缺 `machine_id`）：
/// - S8/S11：多钩子本机 `rejected`（无论原态 `cancel_pending` 还是 `sent`）仍取消服务器排队项；
/// - S11：删 `remote` 后对 `settling`/`landed` 行仍拒绝取消；
/// - S9：本机中心暂时出错时 `process_cancel_pending` 跳过不静默写成 `canceled`；
/// - M6：拿不到 `machine_id` 时报错绝不假取消。
#[test]
fn local_rejected_cancels_server_entry_and_missing_local_or_machine_id_is_safe() {
    let w = World::new("cancel-s8-s9-s11-m6");
    let a = w.machine("alpha");
    let git_a = Git::discover(&a.repo, false).unwrap();

    // 装一个由标志文件控制是否拒绝的本地额外 pre-land 钩子（排在 upstream 前面）。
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
    let orig_pre = w.git(&a.repo, &["config", "--get-all", "aigit.preLand"]);
    w.git(&a.repo, &["config", "--unset-all", "aigit.preLand"]);
    w.git(&a.repo, &["config", "--add", "aigit.preLand", "localguard"]);
    for line in orig_pre.lines() {
        w.git(&a.repo, &["config", "--add", "aigit.preLand", line.trim()]);
    }
    let base_path = w
        .env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let joined_path = format!("{}:{base_path}", extra_bin.display());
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

    // 1. S8：cancel_pending 本机变 rejected -> 仍取消服务器排队项。
    w.edit(&a, "f0.txt", 1, "s8-case");
    w.ok(&a.wt, &["land", "--no-wait"]);
    run_q(&["queue", "run", "--json"]);
    w.sync(&a);
    let e1 = w.local_entries(&a)[0].clone();
    let e1_id = e1["entry"].as_i64().unwrap();
    let e1_ver = e1["version"].as_str().unwrap().to_string();
    State::open(&git_a.data_dir)
        .unwrap()
        .move_request(e1_id, &e1_ver, "sent", "cancel_pending", None, "")
        .unwrap();
    std::fs::write(&extra_deny, "1").unwrap();
    run_q(&["queue", "retry", &e1_id.to_string(), "--json"]);
    run_q(&["queue", "run", "--json"]);
    assert_eq!(w.local_entries(&a)[0]["state"], "rejected");
    w.sync(&a);
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["state"],
        "canceled",
        "S8: cancel_pending 本机变 rejected 后仍必须取消服务器条目"
    );

    // 2. S11：sent 本机被他钩子拒绝 -> 仍取消服务器排队项。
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
        "canceled",
        "S11: sent 本机被他钩子拒绝后仍必须取消服务器条目"
    );

    // 3. S9 & M6：指向无效目录模拟本机中心暂时出错（非 not_found）和缺 machine_id。
    let mut m_broken = Machine::from_git(git_a.clone()).unwrap();
    m_broken.run = Runner::new(&w.root.join("no-such-dir"));
    let st = State::open(&git_a.data_dir).unwrap();
    let ch = "a".repeat(32);
    st.ask(Ask {
        entry: 554,
        change: &ch,
        version: "v554",
        reverts: "",
        rollback_to: "",
        who: "",
    })
    .unwrap();
    st.move_request(554, "v554", "new", "cancel_pending", None, "")
        .unwrap();
    drop(st);
    let mut link = InterceptLink::new(&w);
    // check_requests -> forward_cancels -> process_cancel_pending 应跳过 554 保持 cancel_pending（S9）。
    let _ = aigit_upstream::up::check_requests(&mut m_broken, &mut link);
    assert_eq!(
        State::open_readonly(&git_a.data_dir)
            .unwrap()
            .unwrap()
            .request(554)
            .unwrap()
            .unwrap()
            .state,
        "cancel_pending",
        "S9: 本机中心出错时不得把 cancel_pending 静默写成 canceled"
    );
    // M6：清缓存 machine 后，find_and_cancel_on_server 必须显式报错。
    m_broken.state.delete_meta("machine").unwrap();
    let r554 = m_broken.state.request(554).unwrap().unwrap();
    let res: Result<CancelServerOutcome, _> = aigit_upstream::up::find_and_cancel_on_server(
        &m_broken,
        &mut link,
        &aigit_upstream::up::CancelTarget::from_request(&r554),
    );
    assert!(
        res.is_err(),
        "M6: 拿不到 machine_id 时必须报错，绝不能假装已取消：{res:?}"
    );

    // 4. S11：删掉 remote 后，对已 settling 行拒绝取消；对在途 sent 行，重问（stage=land）
    //    保留 ask_cancel=true（不折成匿名 waiting），取消（stage=cancel）答 pending 不谎报已取消；
    //    从未送出的 new 行仍放行。
    let st = State::open(&git_a.data_dir).unwrap();
    for (entry, ver, target_state, se) in [
        (555, "v555", "settling", Some(88)),
        (556, "v556", "sent", Some(89)),
        (557, "v557", "new", None),
    ] {
        st.ask(Ask {
            entry,
            change: &ch,
            version: ver,
            reverts: "",
            rollback_to: "",
            who: "",
        })
        .unwrap();
        if target_state != "new" {
            st.move_request(entry, ver, "new", target_state, se, "")
                .unwrap();
        }
    }
    drop(st);
    w.git(&a.repo, &["config", "--unset", "aigit-upstream.remote"]);
    let dec_cancel_settling = pre_land(
        &git_a,
        &json!({
            "stage": "cancel",
            "entry": 555,
            "change": ch,
            "version": "v555",
        }),
    )
    .unwrap();
    assert!(
        matches!(dec_cancel_settling, Decision::Deny(_)),
        "S11: 删掉 remote 后对已 settling 行仍应拒绝取消：{dec_cancel_settling:?}"
    );
    let dec_land_sent = pre_land(
        &git_a,
        &json!({
            "stage": "land",
            "entry": 556,
            "change": {"id": ch},
            "version": "v556",
        }),
    )
    .unwrap();
    assert!(
        matches!(
            dec_land_sent,
            Decision::Pending {
                ask_cancel: true,
                ..
            }
        ),
        "S11: 删掉 remote 后重问已 sent 行必须保留 ask_cancel=true，不得放行变成匿名 waiting：{dec_land_sent:?}"
    );
    let dec_cancel_sent = pre_land(
        &git_a,
        &json!({
            "stage": "cancel",
            "entry": 556,
            "change": ch,
            "version": "v556",
        }),
    )
    .unwrap();
    assert!(
        matches!(dec_cancel_sent, Decision::Pending { .. }),
        "S11: 删掉 remote 后取消已 sent 行不得谎报放行：{dec_cancel_sent:?}"
    );
    let dec_land_new = pre_land(
        &git_a,
        &json!({
            "stage": "land",
            "entry": 557,
            "change": {"id": ch},
            "version": "v557",
        }),
    )
    .unwrap();
    assert_eq!(
        dec_land_new,
        Decision::Allow,
        "从未送出的 new 行在无 remote 时应照常放行"
    );
}
