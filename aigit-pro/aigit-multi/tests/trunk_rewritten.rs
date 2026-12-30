//! 端到端场景 5：共有主干被强推改写报 `remote_rewritten`、主干不动而版本照推照收、
//! `state.json` 丢了从远端现状单恢复 `synced_shared` 仍能认出改写；
//! 以及第 5 节收版本关闭时的 `synced_shared` 与“撤回未进对端 `synced_shared`”两个等。

use crate::common;
use crate::common::Cluster;
use serde_json::json;
use std::fs;

/// 场景 5：远端被强推改写 -> 报 `remote_rewritten`，主干不合、不退、不推，版本照推照收；
/// 删除 `state.json` 后仍能从远端本机现状单取回 `synced_shared` 认出改写。
#[test]
fn scenario5_remote_rewritten_alarms_keeps_trunk_untouched_and_survives_state_loss() {
    let cluster = Cluster::new("s5-rewritten", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let initial = a.main_commit();

    // 甲落一笔并推上共有主干，乙跟上：两台 synced_shared 都是 l1。
    let wa = a.connect("wa");
    a.write(&wa, "l1.txt", "landed once\n");
    a.land(&wa);
    let l1 = a.main_commit();
    a.run_once_ok();
    b.run_once_ok();
    assert_eq!(b.main_commit(), l1);
    assert_eq!(b.status_json()["trunk"]["synced_shared"], l1);

    // 远端 `refs/heads/main` 被强推回滚到 initial（不再是 l1 的后代）。
    a.inner.git(
        &cluster.remote,
        &["update-ref", "refs/heads/main", &initial],
    );

    // 乙另开一个在做的改动，验证报 remote_rewritten 时版本照推照收。
    let wb = b.connect("wb");
    b.write(&wb, "wip.txt", "still syncs versions\n");
    let cb = b.publish(&wb)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let rb = b.run_once_ok();
    assert_eq!(rb["pushed_main"], false, "{rb}");
    assert_eq!(rb["yielded"], false, "{rb}");
    assert_eq!(b.main_commit(), l1, "local trunk must not move");
    assert_eq!(
        cluster
            .remote_refs()
            .get("refs/heads/main")
            .map(String::as_str),
        Some(initial.as_str()),
        "remote main must not be overwritten"
    );

    // 核对 remote_rewritten 警报：无插件名、给出两边提交号、办法写明“还没定，先别动远端，叫负责人看”。
    assert_remote_rewritten_alarm(&b.status_json(), &l1, &initial);

    // 版本照推照收：甲能收到乙的新改动 cb。
    let ra = a.run_once_ok();
    assert_eq!(ra["pushed_main"], false, "{ra}");
    assert_eq!(ra["received"], 1, "{ra}");
    assert!(a.open_changes().iter().any(|c| c["id"] == cb));
    assert!(common::has_alarm(&a.status_json(), "remote_rewritten"));

    // remote_rewritten 改由 status 现算，不再写入 state.json::trunk_alarm。
    let st_file: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(b.data_dir().join("multi").join("state.json")).unwrap(),
    )
    .unwrap();
    assert!(
        st_file
            .get("trunk_alarm")
            .is_none_or(serde_json::Value::is_null),
        "remote_rewritten must not be persisted in trunk_alarm: {st_file}"
    );

    // 删除乙的 state.json 后无需重跑一轮，status 立刻从远端本机现状单抄本现算出 remote_rewritten！
    fs::remove_file(b.data_dir().join("multi").join("state.json")).unwrap();
    assert!(
        common::has_alarm(&b.status_json(), "remote_rewritten"),
        "status must compute remote_rewritten live right after state.json loss"
    );
    let rb2 = b.run_once_ok();
    assert_eq!(rb2["pushed_main"], false, "{rb2}");
    assert_eq!(
        cluster
            .remote_refs()
            .get("refs/heads/main")
            .map(String::as_str),
        Some(initial.as_str())
    );
    assert!(
        common::has_alarm(&b.status_json(), "remote_rewritten"),
        "must still detect rewrite from remote self manifest after state.json loss"
    );
}

fn assert_remote_rewritten_alarm(st: &serde_json::Value, synced: &str, shared: &str) {
    let rr = common::find_alarm(st, "remote_rewritten")
        .unwrap_or_else(|| panic!("expected remote_rewritten alarm: {}", st["alarms"]));
    let text = rr["text"].as_str().unwrap();
    assert!(!text.contains("aigit-multi"), "{text}");
    assert!(text.contains(synced), "{text}");
    assert!(text.contains(shared), "{text}");
    assert!(text.contains("还没定，先别动远端，叫负责人看"), "{text}");
}

/// 第 5 节：收版本“对面关了”的两个等之一——本机主干还没包含对端现状单的 `synced_shared` 时不关。
#[test]
fn close_waits_until_local_main_contains_peer_synced_shared() {
    let cluster = Cluster::new("s5-wait-synced", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa1 = a.connect("wa1");
    a.write(&wa1, "c1.txt", "change 1\n");
    let c1 = a.publish(&wa1)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();
    b.run_once_ok();
    assert!(b.open_changes().iter().any(|c| c["id"] == c1));

    // 甲落另一笔推进共有主干，同时关掉 c1，使甲单子的 synced_shared 前进。
    let wa_other = a.connect("wa_other");
    a.write(
        &wa_other,
        "shared.txt",
        "alpha advances shared\nbase line 2\n",
    );
    a.land(&wa_other);
    a.request(&json!({"op": "close", "change": c1, "reason": "closed"}));
    a.run_once_ok();

    // 乙在 main 上做冲突手工提交挡住主干推进，乙主干尚不含甲单子的 synced_shared -> 不能关 c1。
    let manual_b = b.manual_commit_on_main("shared.txt", "beta block\nbase line 2\n", "b block");
    let rb_wait = b.run_once_ok();
    assert_eq!(rb_wait["closed"], 0, "{rb_wait}");
    assert!(
        b.open_changes().iter().any(|c| c["id"] == c1),
        "must not close c1 before local main contains peer synced_shared"
    );

    // 乙撤掉手工提交、主干跟上共有主干 -> c1 在同一轮关闭。
    b.inner.git(b.repo(), &["revert", "--no-edit", &manual_b]);
    let rev_b = b.inner.git(b.repo(), &["rev-parse", "HEAD"]);
    b.request(&json!({"op": "advance", "commit": rev_b}));
    let rb_done = b.run_once_ok();
    assert_eq!(rb_done["closed"], 1, "{rb_done}");
    assert!(!b.open_changes().iter().any(|c| c["id"] == c1));
}

/// 第 5 节（`model-findings.md` 第 3 个反例）：本机主干已有对端改动的撤回提交、
/// 而该撤回还不在对端现状单的 `synced_shared` 历史里时，等对端看到撤回换新单后再决定。
#[test]
fn close_waits_when_revert_is_not_in_peer_synced_shared() {
    let cluster = Cluster::new("s5-wait-revert", &["alpha", "beta", "gamma"]);
    let (a, b, g) = (
        &cluster.machines[0],
        &cluster.machines[1],
        &cluster.machines[2],
    );
    a.install_origin();
    b.install_origin();
    g.install_origin();

    let wa2 = a.connect("wa2");
    a.write(&wa2, "c2.txt", "alpha landing 2\n");
    let c2 = a.publish(&wa2)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();
    b.run_once_ok();
    g.run_once_ok();
    assert!(b.open_changes().iter().any(|c| c["id"] == c2));
    assert!(g.open_changes().iter().any(|c| c["id"] == c2));

    // 甲落地 c2 并推上共有主干，甲的现状单不含 c2 且 synced_shared = l2。
    a.land(&wa2);
    let l2 = a.main_commit();
    a.run_once_ok();
    assert_eq!(
        cluster.remote_manifest_json(&a.machine_id())["synced_shared"],
        l2
    );

    // 丙跟上 l2，撤回 l2 并把撤回提交 r2 推上共有主干（甲此时尚未同步，现状单仍 synced_shared = l2）。
    g.run_once_ok();
    assert_eq!(g.main_commit(), l2);
    let rev = g.inner.aigit_raw(
        g.repo(),
        &["revert", &l2, "-m", "gamma reverts l2"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(rev.code, 0, "{} {}", rev.out, rev.err);
    let q = g.inner.aigit_raw(
        g.repo(),
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(q.code, 0, "{} {}", q.out, q.err);
    let r2 = g.main_commit();
    assert_ne!(r2, l2);
    g.run_once_ok();

    // 乙先拿到 r2 和甲的旧单子（synced_shared = l2，不含 r2）：必须等，不能关 c2。
    let rb_reverted = b.run_once_ok();
    assert_eq!(b.main_commit(), r2);
    assert_eq!(
        rb_reverted["closed"], 0,
        "beta must wait when revert r2 is not in alpha's synced_shared: {rb_reverted}"
    );
    assert!(
        b.open_changes().iter().any(|c| c["id"] == c2),
        "c2 must remain open on beta until alpha sees r2 and updates its manifest"
    );

    // 甲跟上 r2 并同步工作目录后写出 synced_shared = r2 的新现状单，乙此时才安全关闭 c2。
    a.run_once_ok();
    assert_eq!(a.main_commit(), r2);
    a.sync_workdir(&wa2);
    a.run_once_ok();
    assert_eq!(
        cluster.remote_manifest_json(&a.machine_id())["synced_shared"],
        r2
    );

    let rb_final = b.run_once_ok();
    assert_eq!(rb_final["closed"], 1, "{rb_final}");
    assert!(!b.open_changes().iter().any(|c| c["id"] == c2));
}

/// 空转指纹包含 `repo.site()`：仓库目录搬家后即使无事件也不误命中空转快路径，
/// 而是走完整一轮核对本机现状单 `site`（并在 `--moved` 接管后刷新远端 `site`）。
#[test]
fn idle_fingerprint_includes_repo_site_on_directory_move() {
    let cluster = Cluster::new("site-fp", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    // install 第一轮开头远端为空，先跑一轮落稳指纹，再确认空转命中 noop: true。
    a.run_once_ok();
    let idle = a.run_once_ok();
    assert_eq!(idle["noop"], true, "expected idle noop before move: {idle}");

    let orig = a.repo().to_path_buf();
    let moved = cluster.root.join("alpha-moved");
    fs::rename(&orig, &moved).unwrap();

    let aigit_exe = a.inner.aigit.to_string_lossy().into_owned();
    let res = a.inner.exec(
        common::multi_bin(),
        &moved,
        &["run", "--once", "--json"],
        &[("AIGIT_EXE", aigit_exe.as_str())],
        None,
    );
    // 先搬回原路径保证即便断言失败 Cluster::drop 也能正常清理。
    fs::rename(&moved, &orig).unwrap();

    assert_ne!(
        res.code, 0,
        "moved repo must break idle fingerprint and detect duplicate_machine: {}",
        res.out
    );
    assert_eq!(res.json["error"], "duplicate_machine", "{}", res.out);
}

/// `offline_since` 按远端分桶：切到另一个可用远端再切回时保留原远端的离线起点。
#[test]
fn offline_since_tracked_per_remote_across_switch() {
    let cluster = Cluster::new("off-per-rem", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();

    // origin 断网 -> 记下 origin 的 offline_since。
    let dead = cluster.root.join("dead-origin.git");
    a.set_remote_url(dead.to_str().unwrap());
    assert_ne!(a.run_once().code, 0);
    let orig_since = a.status_json()["offline_since"]
        .as_i64()
        .expect("origin offline_since");

    // 切到可连通的 backup 远端并成功同步一轮：backup 无离线起点。
    a.inner.git(
        a.repo(),
        &["remote", "add", "backup", cluster.remote.to_str().unwrap()],
    );
    a.config("aigit-multi.remote", "backup");
    assert!(a.status_json()["offline_since"].is_null());
    a.run_once_ok();
    assert!(a.status_json()["offline_since"].is_null());

    // 切回 origin：原离线起点仍保留；恢复连通后清空。
    a.config("aigit-multi.remote", "origin");
    assert_eq!(a.status_json()["offline_since"].as_i64(), Some(orig_since));
    a.set_remote_url(cluster.remote.to_str().unwrap());
    a.run_once_ok();
    assert!(a.status_json()["offline_since"].is_null());
}
