//! 端到端场景 4：本机主干段含第三类提交冲突时停下报 `main_conflict` 且不退回、版本照推照收；
//! 以及 `aigit-multi.alarmAfter` / `not_shared` 警报。

use crate::common;
use crate::common::Cluster;
use serde_json::json;

/// 场景 4：本机那一段里有人在 `main` 上用 git 做的提交和共有主干冲突：
/// 停下报 `main_conflict`，什么都不退；版本照推照收；按指引 `git revert` 后恢复合并。
#[test]
fn scenario4_manual_commit_conflict_alarms_keeps_versions_flowing_and_recovers() {
    let cluster = Cluster::new("s4-manual-conflict", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    // 甲改 shared.txt 落地并推上共有主干。
    let wa = a.connect("wa");
    a.write(&wa, "shared.txt", "alpha shared\nbase line 2\n");
    a.land(&wa);
    let alpha_main = a.main_commit();
    a.run_once_ok();

    // 乙先在本机落一个普通改动，再在 main 上做手工 git 提交改 shared.txt 同一行。
    let wb = b.connect("wb");
    b.write(&wb, "beta_work.txt", "local landing\n");
    b.land(&wb);
    let manual_sha = b.manual_commit_on_main(
        "shared.txt",
        "beta manual commit\nbase line 2\n",
        "human manual edit",
    );
    let beta_main_before = b.main_commit();
    assert_eq!(beta_main_before, manual_sha);

    // 同时乙有一个在做的改动，甲也有一个新的在做的改动（验证版本照推照收）。
    b.write(&wb, "in_progress_b.txt", "wip b\n");
    let cb = b.publish(&wb)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    a.write(&wa, "in_progress_a.txt", "wip a\n");
    let ca = a.publish(&wa)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (sender, recipient) = (a.machine_id(), b.machine_id());
    a.config("aigit-multi.fact.message", "v1:publish");
    b.config("aigit-multi.fact.message", "v1:receive");
    crate::facts::receiver(b, "message", 1);
    let id = format!("{sender}:1");
    let message = json!({"format": 1, "clock": 1, "messages": { (&id): {
        "id": id, "clock": 1, "body": "parallel message", "from_machine": sender,
        "to_machine": recipient, "from_agent": null, "to_agent": null, "to_session": null
    }}});
    let message = serde_json::to_vec(&message).unwrap();
    let oid = crate::facts::write_fact(a, "message", &message);
    a.run_once_ok();

    // 乙跑一轮：停下报 main_conflict，不退回任何提交，不推主干，但版本照推照收。
    let rb = b.run_once_ok();
    assert_eq!(rb["pushed_main"], false, "{rb}");
    assert_eq!(rb["yielded"], false, "{rb}");
    assert_eq!(rb["pushed_manifest"], true, "{rb}");
    assert_eq!(
        b.main_commit(),
        beta_main_before,
        "must not rollback anything"
    );
    assert_eq!(
        cluster
            .remote_refs()
            .get("refs/heads/main")
            .map(String::as_str),
        Some(alpha_main.as_str())
    );

    // 核对 main_conflict 警报内容：无插件名、列冲突文件、列手工提交、只给 git revert 一种办法。
    assert_main_conflict_alarm_and_versions(b, &cluster, &manual_sha, &ca, &cb);
    assert_eq!(crate::facts::read(b, "message")["sources"][&sender], oid);
    assert_eq!(
        b.inner
            .git(b.repo(), &["cat-file", "blob", &oid])
            .as_bytes(),
        message
    );

    // 人照警报指引在 main 上 git revert 该手工提交并推进主干，下一轮自动合并并清掉警报。
    b.inner.git(b.repo(), &["revert", "--no-edit", &manual_sha]);
    let rev_sha = b.inner.git(b.repo(), &["rev-parse", "HEAD"]);
    b.request(&json!({"op": "advance", "commit": rev_sha}));

    let rb2 = b.run_once_ok();
    assert_eq!(rb2["merged_main"], true, "{rb2}");
    assert_eq!(rb2["pushed_main"], true, "{rb2}");
    assert_eq!(rb2["received"], 1, "ca should now be received: {rb2}");
    assert!(b.open_changes().iter().any(|c| c["id"] == ca));
    assert!(
        !b.status_json()["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == "main_conflict"),
        "main_conflict alarm must clear after merge"
    );
}

#[test]
fn merge_after_first_conflicting_landing_blocks_yield() {
    let cluster = Cluster::new("s4-merge", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let base = b.main_commit();
    let wa = a.connect("wa");
    a.write(&wa, "shared.txt", "alpha\nbase line 2\n");
    a.land(&wa);
    a.run_once_ok();

    let wb = b.connect("wb");
    b.write(&wb, "shared.txt", "beta\nbase line 2\n");
    b.land(&wb);
    let owned = b.main_commit();
    let git = |args: &[&str]| b.inner.git(b.repo(), args);
    let side = git(&[
        "commit-tree",
        &format!("{base}^{{tree}}"),
        "-p",
        &base,
        "-m",
        "side",
    ]);
    let merge = git(&[
        "commit-tree",
        &format!("{owned}^{{tree}}"),
        "-p",
        &owned,
        "-p",
        &side,
        "-m",
        "merge side",
    ]);
    assert_eq!(
        b.request(&json!({"op":"advance", "commit":merge}))["ok"],
        true
    );
    assert_yield_blocked(b, &merge);
}

#[test]
fn locally_landed_peer_version_blocks_yield() {
    let cluster = Cluster::new("s4-peer-landing", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let wa = a.connect("wa");
    a.write(&wa, "shared.txt", "peer draft\nbase line 2\n");
    let draft = a.publish(&wa);
    let cid = draft["status"]["change"]["id"].as_str().unwrap();
    let version = draft["status"]["version"]["commit"].as_str().unwrap();
    a.run_once_ok();
    b.run_once_ok();
    assert!(
        b.open_changes()
            .iter()
            .any(|ch| ch["id"] == cid && ch["dir"]["machine"] == a.machine_id())
    );
    let landing = crate::regressions_f06_f09::enqueue_and_land(b, cid, version);
    a.manual_commit_on_main("shared.txt", "alpha main\nbase line 2\n", "competing main");
    assert_eq!(a.run_once_ok()["pushed_main"], true);
    assert_yield_blocked(b, &landing);
}

fn assert_yield_blocked(b: &crate::common::Machine, tip: &str) {
    let result = b.run_once_ok();
    assert_eq!(result["yielded"], false, "{result}");
    assert_eq!(result["pushed_main"], false, "{result}");
    assert_eq!(b.main_commit(), tip);
    let status = b.status_json();
    assert!(
        status["alarms"].as_array().unwrap().iter().any(|alarm| {
            alarm["kind"] == "main_conflict" && alarm["text"].as_str().unwrap().contains(&tip[..8])
        }),
        "{status}"
    );
}

fn assert_main_conflict_alarm_and_versions(
    b: &common::Machine,
    cluster: &Cluster,
    manual_sha: &str,
    ca: &str,
    cb: &str,
) {
    let st_b = b.status_json();
    let alarms = st_b["alarms"].as_array().unwrap();
    let mc = alarms
        .iter()
        .find(|x| x["kind"] == "main_conflict")
        .unwrap_or_else(|| panic!("missing main_conflict alarm: {alarms:?}"));
    let text = mc["text"].as_str().unwrap();
    assert!(!text.contains("aigit-multi"), "{text}");
    assert!(text.contains("shared.txt"), "{text}");
    assert!(text.contains(&manual_sha[..8]), "{text}");
    assert!(text.contains("git revert"), "{text}");

    let aigit_st = b
        .inner
        .aigit_raw(b.repo(), &["status"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(aigit_st.code, 0, "{} {}", aigit_st.out, aigit_st.err);
    assert!(
        aigit_st.json["plugins"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|p| p["alarms"].as_array().into_iter().flatten())
            .any(|x| x["kind"] == "main_conflict"),
        "aigit status should expose main_conflict: {}",
        aigit_st.json
    );
    assert!(
        cluster
            .remote_refs()
            .keys()
            .any(|k| k.starts_with(&format!("refs/aigit/v/{cb}/"))),
        "beta version must still be pushed during main_conflict"
    );
    assert!(
        st_b["waiting"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["change"] == ca),
        "alpha version should be fetched into waiting while beta trunk paused: {}",
        st_b["waiting"]
    );
}

/// 场景 4 补充：整段里同时有冲突的本机落地和人做的 `aigit revert`（第三类），
/// 整段先看完，绝不先退一半再停下。
#[test]
fn scenario4_human_aigit_revert_in_segment_blocks_any_yield_rollback() {
    let cluster = Cluster::new("s4-human-rev", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    a.write(&wa, "shared.txt", "alpha edit\nbase line 2\n");
    a.land(&wa);
    a.run_once_ok();

    // 乙先落一笔无害改动并由人手动 `aigit revert`，再落一笔改 shared.txt 冲突的改动。
    let wb = b.connect("wb");
    b.write(&wb, "temp.txt", "temp\n");
    b.land(&wb);
    let temp_landing = b.main_commit();
    let rev = b.inner.aigit_raw(
        b.repo(),
        &["revert", &temp_landing, "-m", "人工撤回"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(rev.code, 0, "{} {}", rev.out, rev.err);
    b.sync_workdir(&wb);

    b.write(&wb, "shared.txt", "beta conflict\nbase line 2\n");
    b.land(&wb);
    let main_before = b.main_commit();

    let rb = b.run_once_ok();
    assert_eq!(rb["yielded"], false, "{rb}");
    assert_eq!(b.main_commit(), main_before, "must not roll back anything");
    assert!(
        b.status_json()["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == "main_conflict")
    );
}

/// `aigit-multi.alarmAfter` / `not_shared`：远端连得上且本机落地超时未进共有主干才报，
/// 正常刚落地和离线时不报，`alarmAfter=0` 关闭报警。
#[test]
fn not_shared_alarm_respects_alarm_after_and_offline() {
    let cluster = Cluster::new("s4-alarm-after", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config_unset("aigit-multi.paused");
    // 占住 daemon.lock 模拟常驻在跑（避免报 not_running），同时由本测试手工推进以确定性验证 not_shared。
    let _fake_daemon = aigit_plugin_kit::fsutil::try_lock_exclusive(
        &a.data_dir().join("multi").join("daemon.lock"),
    )
    .unwrap()
    .expect("lock daemon.lock");

    let wa = a.connect("wa");
    a.write(&wa, "unshared.txt", "hello\n");
    a.land(&wa);

    // 刚落地（默认 alarmAfter=600）：正常的“还没进共有主干”不报警。
    let st1 = a.status_json();
    assert_eq!(st1["trunk"]["relation"], "ahead");
    assert_eq!(st1["trunk"]["unshared_landings"], 1);
    assert_eq!(st1["alarms"], json!([]));
    let text1 = aigit_multi::status::render(&st1);
    assert!(text1.contains("本机在前"), "{text1}");
    assert!(text1.contains("本机有 1 次落地还没进共有主干"), "{text1}");

    // 设 alarmAfter=1 并等超过 1 秒，远端连得上 -> 报 not_shared。
    a.config("aigit-multi.alarmAfter", "1");
    std::thread::sleep(std::time::Duration::from_millis(1200));
    let st2 = a.status_json();
    let ns = st2["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["kind"] == "not_shared")
        .unwrap_or_else(|| panic!("expected not_shared alarm: {}", st2["alarms"]));
    assert!(!ns["text"].as_str().unwrap().contains("aigit-multi"));

    // 远端离线时：只记 offline_since，不报 not_shared。
    let dead = cluster.root.join("gone.git");
    a.inner.git(
        a.repo(),
        &["remote", "set-url", "origin", dead.to_str().unwrap()],
    );
    assert_ne!(a.run_once().code, 0);
    let st_off = a.status_json();
    assert!(st_off["offline_since"].is_i64());
    assert!(
        !st_off["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == "not_shared"),
        "offline must not raise not_shared: {}",
        st_off["alarms"]
    );

    // 恢复连通且 alarmAfter=0：不报警。
    a.inner.git(
        a.repo(),
        &[
            "remote",
            "set-url",
            "origin",
            cluster.remote.to_str().unwrap(),
        ],
    );
    a.config("aigit-multi.alarmAfter", "0");
    // 先把 offline_since 清掉（模拟远端可达但有未推落地：用 push_deferred 或直接不推前先推）。
    a.run_once_ok();
    a.write(&wa, "unshared2.txt", "hello2\n");
    a.land(&wa);
    std::thread::sleep(std::time::Duration::from_millis(1200));
    assert!(
        !a.status_json()["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == "not_shared")
    );
}
