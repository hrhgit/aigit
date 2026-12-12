//! 常驻守护进程、状态指纹、锁与 F-11…F-20 / F-26…F-33 回归测试。

mod common;
use common::{
    Cluster, PausedRun, WAIT_LIMIT, collect_git_trace, has_alarm, spawn_daemon,
    spawn_daemon_with_log, wait_until,
};
use serde_json::{Value, json};
use std::fs;
use std::time::Duration;

#[test]
fn f11_f12_keep_days_config_change_and_hourly_expiry_timer() {
    let cluster = Cluster::new("f11-f12", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config("aigit-multi.keepDays", "7");

    // 连续落地 3 次（shared_main 领先首个落地 >= 2 提交）。
    let mut landed_refs = Vec::new();
    for i in 0..3 {
        let w = a.connect(&format!("w{i}"));
        a.write(&w, &format!("f{i}.txt"), &format!("content {i}\n"));
        let p = a.publish(&w);
        let c = p["status"]["change"]["id"].as_str().unwrap().to_string();
        let v = p["status"]["version"]["commit"]
            .as_str()
            .unwrap()
            .to_string();
        a.land(&w);
        landed_refs.push(format!("refs/aigit/v/{c}/{v}"));
    }
    a.run_once_ok();
    a.run_once_ok();
    let refs = cluster.remote_refs();
    for r in &landed_refs {
        assert!(refs.contains_key(r), "keepDays=7 must keep {r}");
    }

    // 空转轮不改 last_expire_check_at；回拨超过 3600s 后下一轮不走空转快路径并刷新计时。
    let st_path = a.data_dir().join("multi").join("state.json");
    let before: Value = serde_json::from_str(&fs::read_to_string(&st_path).unwrap()).unwrap();
    let t0 = before["last_expire_check_at"].as_i64().unwrap();
    let idle = a.run_once_ok();
    assert_eq!(idle["noop"], true);
    let after_idle: Value = serde_json::from_str(&fs::read_to_string(&st_path).unwrap()).unwrap();
    assert_eq!(after_idle["last_expire_check_at"].as_i64(), Some(t0));

    let mut aged = after_idle.clone();
    aged["last_expire_check_at"] = json!(t0 - 4000);
    fs::write(&st_path, serde_json::to_vec_pretty(&aged).unwrap()).unwrap();
    let expired_check = a.run_once_ok();
    assert_eq!(
        expired_check["noop"], false,
        "hourly expire check must not skip"
    );
    let refreshed: Value = serde_json::from_str(&fs::read_to_string(&st_path).unwrap()).unwrap();
    assert!(refreshed["last_expire_check_at"].as_i64().unwrap() >= t0);

    // 调小 keepDays=0 后指纹立刻变化（绝不空转），删掉已进共有主干的落地引用。
    a.config("aigit-multi.keepDays", "0");
    let drop_r = a.run_once_ok();
    assert_eq!(drop_r["noop"], false);
    assert_eq!(drop_r["deleted_refs"], 3);
    let refs_after = cluster.remote_refs();
    for r in &landed_refs {
        assert!(!refs_after.contains_key(r), "keepDays=0 must drop {r}");
    }
}

#[test]
fn f13_concurrent_local_publish_during_theirs_not_swallowed() {
    let cluster = Cluster::new("f13", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wb = b.connect("wb");
    b.write(&wb, "b.txt", "from beta\n");
    b.publish(&wb);
    b.run_once_ok();

    // 甲跑一轮并在 Step 6 拉乙版本前停住（fetch:1 是乙现状单，fetch:2 是乙版本）。
    let paused = PausedRun::spawn(
        a,
        &["run", "--once", "--json"],
        "before_fetch:2",
        cluster.root.join("p-f13"),
        &[],
    );
    paused.wait_ready("f13 pause");

    // 暂停期间本机并发发布一个新改动 c_local。
    let wa = a.connect("wa");
    a.write(&wa, "local.txt", "concurrent\n");
    let pl = a.publish(&wa);
    let c_local = pl["status"]["change"]["id"].as_str().unwrap().to_string();
    let v_local = pl["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    let out = paused.release_and_wait("f13 round");
    assert!(out.status.success());
    let j1: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(j1["received"], 1);
    assert_eq!(j1["pushed_versions"], 0);

    // 下一轮不能空转，必须把 c_local 推上远端。
    let r2 = a.run_once_ok();
    assert_eq!(r2["noop"], false);
    assert_eq!(r2["pushed_versions"], 1);
    assert!(
        cluster
            .remote_refs()
            .contains_key(&format!("refs/aigit/v/{c_local}/{v_local}"))
    );
}

#[test]
fn f14_daemon_all_rejected_does_not_busy_spin() {
    let cluster = Cluster::new("f14", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config_unset("aigit-multi.paused");
    a.config("aigit-multi.versions", "false");
    a.config("aigit-multi.pollInterval", "1");
    a.config("aigit-multi.pushInterval", "1");
    a.config("aigit-multi.idleExit", "30");

    let wa = a.connect("wa");
    a.write(&wa, "m.txt", "ahead\n");
    a.land(&wa);
    let hook = cluster.remote.join("hooks").join("pre-receive");
    aigit_plugin_kit::testing::write_exec(&hook, "#!/bin/sh\necho \"reject all\" >&2\nexit 1\n");

    let trace_dir = cluster.root.join("trace-f14");
    fs::create_dir_all(&trace_dir).unwrap();
    let child = spawn_daemon(a, &[("GIT_TRACE2_EVENT", trace_dir.to_str().unwrap())]);
    wait_until("f14 daemon up", WAIT_LIMIT, || {
        a.status_json()["running"] == true
    });
    std::thread::sleep(Duration::from_millis(2200));

    // 删掉 remote 让守护进程自行退出并统计全部 git 进程数（原缺陷 1.9s 起 352 个）。
    a.config_unset("aigit-multi.remote");
    let out = child.wait_output("f14 daemon", WAIT_LIMIT);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // 只数碰远端的命令：空转时狂刷的是 ls-remote 和 push。不走内置 git 库
    // （AIGIT_NO_LIB=1）时，每 100ms 问一次中心本身就起很多 git 进程，
    // 那不是空转，数总进程数在那种方式下不成立。
    let gits = collect_git_trace(&trace_dir);
    let mut by_cmd = std::collections::BTreeMap::<&str, usize>::new();
    for g in &gits {
        *by_cmd.entry(g.as_str()).or_default() += 1;
    }
    eprintln!("f14 git procs: {} {by_cmd:?}", gits.len());
    let remote_calls: usize = ["ls-remote", "push", "fetch"]
        .iter()
        .map(|c| by_cmd.get(c).copied().unwrap_or(0))
        .sum();
    assert!(
        remote_calls < 16,
        "daemon busy-spun on rejected push: {remote_calls} remote calls of {} git procs ({by_cmd:?})",
        gits.len()
    );
}

#[test]
fn f15_daemon_with_deferred_push_does_not_exit_after_idle_exit() {
    let cluster = Cluster::new("f15", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config_unset("aigit-multi.paused");
    a.config("aigit-multi.pollInterval", "1");
    a.config("aigit-multi.pushInterval", "4");
    a.config("aigit-multi.idleExit", "2");

    // 先做一轮把 last_push_attempt_at 记为当前时间。
    let w1 = a.connect("w1");
    a.write(&w1, "a.txt", "first\n");
    a.publish(&w1);
    a.run_once_ok();

    // 紧接着发布第二版：落入 pushInterval=4 节流窗口（比 idleExit=2 长）。
    let w2 = a.connect("w2");
    a.write(&w2, "b.txt", "deferred\n");
    let p2 = a.publish(&w2);
    let c2 = p2["status"]["change"]["id"].as_str().unwrap().to_string();
    let v2 = p2["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let v2_ref = format!("refs/aigit/v/{c2}/{v2}");

    let child = spawn_daemon(a, &[]);
    wait_until("f15 daemon up", WAIT_LIMIT, || {
        a.status_json()["running"] == true
    });
    // 等到超过 idleExit=2 秒：有欠着的推送，守护进程绝不能退出，直到推上远端才空转退出。
    std::thread::sleep(Duration::from_millis(2500));
    if !cluster.remote_refs().contains_key(&v2_ref) {
        assert_eq!(
            a.status_json()["running"],
            true,
            "daemon exited early with deferred push"
        );
    }
    wait_until("f15 deferred push landed on remote", WAIT_LIMIT, || {
        cluster.remote_refs().contains_key(&v2_ref)
    });
    let out = child.wait_output("f15 daemon exit", WAIT_LIMIT);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn f17_daemon_broken_config_does_not_spam_log_or_git_config() {
    let cluster = Cluster::new("f17", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config_unset("aigit-multi.paused");
    a.config("aigit-multi.pollInterval", "1");
    a.config("aigit-multi.pushInterval", "0");
    a.config("aigit-multi.idleExit", "30");

    let trace_dir = cluster.root.join("trace-f17");
    fs::create_dir_all(&trace_dir).unwrap();
    let log_path = a.data_dir().join("multi").join("daemon.log");
    fs::create_dir_all(log_path.parent().unwrap()).unwrap();
    let log_file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .unwrap();
    let child = spawn_daemon_with_log(
        a,
        log_file,
        &[("GIT_TRACE2_EVENT", trace_dir.to_str().unwrap())],
    );
    wait_until("f17 daemon up", WAIT_LIMIT, || {
        a.status_json()["running"] == true
    });

    // 运行中把 pollInterval 写坏：留用旧好配置、日志只记一次，不每 100ms 刷屏或狂起 git config。
    a.config("aigit-multi.pollInterval", "not-a-number");
    wait_until("f17 log records config err", WAIT_LIMIT, || {
        fs::read_to_string(&log_path)
            .map(|s| s.contains("配置"))
            .unwrap_or(false)
    });
    // 配置写坏期间，用旧配置照常跑出一轮真实同步：state.json 保留独立 config_error，不覆盖成功 last_round。
    let wa = a.connect("wa");
    let vref_bad = publish_file_vref(a, &wa, "during_bad_cfg.txt", "syncs with old cfg\n");
    wait_until("f17 sync with old cfg", WAIT_LIMIT, || {
        cluster.remote_refs().contains_key(&vref_bad)
    });
    std::thread::sleep(Duration::from_millis(600));
    let st_during = read_state_json(a).expect("state.json during bad config");
    assert_eq!(
        st_during["last_round"]["ok"], true,
        "config error must not clobber real ok last_round: {st_during}"
    );
    assert!(
        st_during["config_error"]["text"]
            .as_str()
            .is_some_and(|s| s.contains("pollInterval")),
        "expected dedicated config_error in state.json: {st_during}"
    );
    let log = fs::read_to_string(&log_path).unwrap_or_default();
    let cfg_lines = log.lines().filter(|l| l.contains("配置")).count();
    assert!(
        cfg_lines <= 2,
        "daemon spammed config error log ({cfg_lines} lines):\n{log}"
    );

    // 修好配置并发布改动，守护进程自动清除 config_error 并同步上远端。
    a.config("aigit-multi.pollInterval", "1");
    wait_until("f17 config_error cleared", WAIT_LIMIT, || {
        read_state_json(a).is_some_and(|v| v.get("config_error").is_none_or(Value::is_null))
    });
    let vref = publish_file_vref(a, &wa, "ok.txt", "recovered\n");
    wait_until("f17 recovered sync", WAIT_LIMIT, || {
        cluster.remote_refs().contains_key(&vref)
    });

    a.config_unset("aigit-multi.remote");
    let out = child.wait_output("f17 daemon", WAIT_LIMIT);
    assert!(out.status.success());
    let cfg_calls = collect_git_trace(&trace_dir)
        .into_iter()
        .filter(|c| c == "config")
        .count();
    assert!(cfg_calls < 20, "too many git config calls: {cfg_calls}");
}

fn publish_file_vref(a: &common::Machine, wt: &std::path::Path, file: &str, body: &str) -> String {
    a.write(wt, file, body);
    let p = a.publish(wt);
    let c = p["status"]["change"]["id"].as_str().unwrap();
    let v = p["status"]["version"]["commit"].as_str().unwrap();
    format!("refs/aigit/v/{c}/{v}")
}

fn read_state_json(a: &common::Machine) -> Option<Value> {
    fs::read_to_string(a.data_dir().join("multi").join("state.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
}

#[test]
fn f19_forgotten_alarm_survives_deleting_state_json() {
    let cluster = Cluster::new("f19", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let a_id = a.machine_id();

    let wa = a.connect("wa");
    for i in 0..3 {
        a.write(&wa, "a.txt", &format!("v{i}\n"));
        a.publish(&wa);
    }
    let paused = PausedRun::spawn(
        a,
        &["run", "--once", "--json"],
        "before_push:2",
        cluster.root.join("p-f19"),
        &[],
    );
    paused.wait_ready("f19 pause");
    b.run_once_ok();
    assert_eq!(b.multi(&["forget", "alpha", "--json"]).code, 0);
    let out = paused.release_and_wait("f19 cas");
    assert!(!out.status.success());

    // 删掉 state.json 后，status 仍从本机抄本现算出 forgotten 警报与 forgotten: true。
    let _ = fs::remove_file(a.data_dir().join("multi").join("state.json"));
    let st = a.status_json();
    assert!(has_alarm(&st, "forgotten"));
    let self_m = st["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["machine"] == a_id)
        .unwrap();
    assert_eq!(self_m["forgotten"], true);
}

#[test]
fn f20_waiting_change_recovers_after_versions_toggle_and_main_advance() {
    let cluster = Cluster::new("f20", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    // 甲落地 shared.txt 并基于 L1 发新版 c2；乙在 main 上手工冲突提交使乙暂不合主干 -> c2 停在 waiting=1。
    let w1 = a.connect("w1");
    a.write(&w1, "shared.txt", "alpha step\nbase line 2\n");
    a.land(&w1);
    let w2 = a.connect("w2");
    a.write(&w2, "after.txt", "on l1\n");
    let c2 = a.publish(&w2)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();

    let manual_sha =
        b.manual_commit_on_main("shared.txt", "beta manual\nbase line 2\n", "b manual");
    let rb1 = b.run_once_ok();
    assert_eq!(rb1["waiting"], 1);
    assert!(!b.open_changes().iter().any(|x| x["id"] == c2));

    // 乙切 versions=false，撤掉手工冲突提交并跑一轮使主干合上 L1，再切回 versions=true。
    b.config("aigit-multi.versions", "false");
    b.inner.git(b.repo(), &["revert", "--no-edit", &manual_sha]);
    let rev_sha = b.inner.git(b.repo(), &["rev-parse", "HEAD"]);
    b.request(&json!({"op": "advance", "commit": rev_sha}));
    b.run_once_ok();
    b.config("aigit-multi.versions", "true");

    let rb2 = b.run_once_ok();
    assert_eq!(rb2["noop"], false);
    assert_eq!(
        rb2["received"], 1,
        "waiting change must be received after toggle: {rb2}"
    );
    assert!(b.open_changes().iter().any(|x| x["id"] == c2));
}

#[test]
fn f26_f33_uninstall_bad_config_offline_rerun_and_forget_edge_cases() {
    let cluster = Cluster::new("f26-f33", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let b_id = b.machine_id();

    // 1. forget 排除本机同名歧义、支持前缀、不把 "<已注销>" 当名字匹配。
    a.config("aigit.machineName", "beta");
    a.run_once_ok();
    b.run_once_ok();
    let fg = a.multi(&["forget", "beta", "--json"]);
    assert_eq!(
        fg.code, 0,
        "own name must not collide in forget: {} {}",
        fg.out, fg.err
    );
    assert_eq!(fg.json["machine"], b_id);
    let bad_lit = a.multi(&["forget", "<已注销>", "--json"]);
    assert_ne!(bad_lit.code, 0);
    assert_eq!(bad_lit.json["error"], "not_found");
    let by_prefix = a.multi(&["forget", &b_id[..8], "--json"]);
    assert_eq!(by_prefix.code, 0);
    assert_eq!(by_prefix.json["already_forgotten"], true);

    // 2. uninstall 配置写错必须报错 config（不吞错返 ok: true）。
    a.config("aigit-multi.pollInterval", "bad");
    let bad_un = a.multi(&["uninstall", "--json"]);
    assert_ne!(bad_un.code, 0);
    assert_eq!(bad_un.json["error"], "config");
    a.config("aigit-multi.pollInterval", "1");

    // 3. 离线 uninstall 撤钩子但留着 remote 以便联网重跑补清，联网重跑后清干净 multi/ 目录。
    let dead = cluster.root.join("offline.git");
    a.inner.git(
        a.repo(),
        &["remote", "set-url", "origin", dead.to_str().unwrap()],
    );
    let un1 = a.multi(&["uninstall", "--json"]);
    assert_eq!(un1.code, 0, "{} {}", un1.out, un1.err);
    assert_eq!(un1.json["remote_cleaned"], false);
    assert!(un1.json["warning"].as_str().is_some());
    assert_eq!(
        a.inner
            .git(a.repo(), &["config", "--get", "aigit-multi.remote"])
            .trim(),
        "origin"
    );

    a.inner.git(
        a.repo(),
        &[
            "remote",
            "set-url",
            "origin",
            cluster.remote.to_str().unwrap(),
        ],
    );
    let un2 = a.multi(&["uninstall", "--json"]);
    assert_eq!(un2.code, 0, "{} {}", un2.out, un2.err);
    assert_eq!(un2.json["remote_cleaned"], true);
    assert!(un2.json["warning"].is_null());
    assert!(
        !a.data_dir().join("multi").exists(),
        "uninstall must remove entire multi/ dir"
    );
}

#[test]
fn f27_f29_f32_corrupt_peer_isolated_remote_switch_and_waiting_cleanup() {
    let cluster = Cluster::new("f27-f32", &["alpha", "beta", "gamma"]);
    let (a, b, g) = (
        &cluster.machines[0],
        &cluster.machines[1],
        &cluster.machines[2],
    );
    a.install_origin();
    b.install_origin();
    g.install_origin();
    let b_id = b.machine_id();
    let g_id = g.machine_id();

    // 1. 乙现状单损坏不影响甲收丙的改动，同时 status 报出 peer_error 警报。
    cluster.set_remote_manifest_bytes(a, &b_id, b"{not valid json");
    let wg = g.connect("wg");
    g.write(&wg, "g.txt", "from gamma\n");
    let cg = g.publish_id(&wg);
    g.run_once_ok();

    let ra = a.run_once_ok();
    assert_eq!(ra["received"], 1);
    assert!(a.open_changes().iter().any(|x| x["id"] == cg));
    assert!(has_alarm(&a.status_json(), "peer_error"));

    // 2. 丙在远端消失：甲保留 cg 不关，且 status 标 missing_on_remote: true。
    cluster.delete_remote_ref(&format!("refs/aigit/machines/{g_id}"));
    let ra2 = a.run_once_ok();
    assert_eq!(ra2["closed"], 0);
    assert!(a.open_changes().iter().any(|x| x["id"] == cg));
    let gm = a.status_json()["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["machine"] == g_id)
        .cloned()
        .unwrap();
    assert_eq!(gm["missing_on_remote"], true);

    // 3. 切换 remote 后旧远端的错误/last_round 不串到新远端。
    a.inner.git(
        a.repo(),
        &["remote", "add", "backup", cluster.remote.to_str().unwrap()],
    );
    a.config("aigit-multi.remote", "backup");
    let st_sw = a.status_json();
    assert_eq!(st_sw["remote"], "backup");
    assert!(st_sw["last_round"].is_null());
    assert_eq!(st_sw["alarms"], json!([]));

    // 4. waiting 改动在对端关闭后，本机暂存引用被清理干净。
    a.config("aigit-multi.remote", "origin");
    let w1 = g.connect("w1");
    g.write(&w1, "shared.txt", "g main\nbase line 2\n");
    g.land(&w1);
    let w2 = g.connect("w2");
    g.write(&w2, "wait.txt", "waiting\n");
    let cw = g.publish(&w2)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    g.run_once_ok();
    a.manual_commit_on_main("shared.txt", "a manual\nbase line 2\n", "a manual");
    a.run_once_ok();
    let st_prefix = format!("refs/aigit/remote/origin/v/{cw}/");
    assert!(
        !a.local_refs(&st_prefix).is_empty(),
        "waiting staging ref must exist"
    );
    g.request(&json!({"op": "close", "change": cw, "reason": "closed"}));
    g.run_once_ok();
    a.run_once_ok();
    assert!(
        a.local_refs(&st_prefix).is_empty(),
        "orphan waiting staging ref must be cleaned"
    );
}
