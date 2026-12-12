//! 端到端场景 6：推成合并提交后 `advance` 前被杀恢复无多余合并提交；
//! 推成后本机又落新改动导致分叉的收敛；让路退回排着时不重复退且 `status` 展示排队条目。

mod common;
use common::Cluster;
use serde_json::json;

/// 场景 6a：推成合并提交以后、`advance` 之前用现有故障注入 `push:1=kill_after` 杀掉，
/// 下一轮看到本机在后直接 `advance` 接上，没有多余的合并提交。
#[test]
fn scenario6_kill_after_merge_push_before_advance_recovers_without_extra_merge() {
    let cluster = Cluster::new("s6-kill-merge", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    let wb = b.connect("wb");

    a.write(&wa, "a_only.txt", "alpha\n");
    a.land(&wa);
    a.run_once_ok();

    b.write(&wb, "b_only.txt", "beta\n");
    b.land(&wb);
    let beta_before = b.main_commit();

    // 乙分叉合并，在 push:1（推合并提交）成功后、advance 之前立即被杀（exit 86）。
    let killed = b.multi_env(
        &["run", "--once", "--json"],
        &[("AIGIT_TEST_ERRORPOINT", "push:1=kill_after")],
    );
    assert_eq!(
        killed.code, 86,
        "expected kill_after exit 86: {} {}",
        killed.out, killed.err
    );

    // 远端已经收到合并提交，但乙的本机主干还没动。
    let remote_merged = cluster
        .remote_refs()
        .get("refs/heads/main")
        .cloned()
        .expect("remote main");
    assert_ne!(remote_merged, beta_before);
    assert_eq!(b.main_commit(), beta_before);

    // 下一轮乙看到本机在后，直接 advance 到 remote_merged，不产生第二个合并提交。
    let rb2 = b.run_once_ok();
    assert_eq!(rb2["advanced_main"], true, "{rb2}");
    assert_eq!(rb2["merged_main"], false, "{rb2}");
    assert_eq!(rb2["pushed_main"], false, "{rb2}");
    assert_eq!(b.main_commit(), remote_merged);
    assert_eq!(
        cluster
            .remote_refs()
            .get("refs/heads/main")
            .map(String::as_str),
        Some(remote_merged.as_str())
    );

    // 甲也跟上，历史里只有 1 个合并提交。
    a.run_once_ok();
    assert_eq!(a.main_commit(), remote_merged);
    let merges = a
        .inner
        .git(a.repo(), &["rev-list", "--merges", &remote_merged]);
    assert_eq!(merges.lines().count(), 1, "merges={merges}");
}

/// 场景 6b：推成合并提交、尚未 `advance` 时本机又落了一笔（等价于 `advance` 因本机主干走了而失败），
/// 下一轮再次分叉并合并一次，照样收敛且新落地内容完整保留。
#[test]
fn scenario6_local_landing_after_merge_push_remerges_and_converges() {
    let cluster = Cluster::new("s6-race-land", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    let wb = b.connect("wb");

    a.write(&wa, "a1.txt", "a1\n");
    a.land(&wa);
    a.run_once_ok();

    b.write(&wb, "b1.txt", "b1\n");
    b.land(&wb);

    // 推成合并提交 M1 后被杀（尚未 advance）。
    let killed = b.multi_env(
        &["run", "--once", "--json"],
        &[("AIGIT_TEST_ERRORPOINT", "push:1=kill_after")],
    );
    assert_eq!(killed.code, 86);

    // 在乙下一轮前，乙本地又落了 b2.txt（使乙相对 M1 再次分叉）。
    b.write(&wb, "b2.txt", "b2\n");
    b.land(&wb);

    let rb2 = b.run_once_ok();
    assert_eq!(rb2["merged_main"], true, "{rb2}");
    assert_eq!(rb2["pushed_main"], true, "{rb2}");
    assert_eq!(rb2["advanced_main"], true, "{rb2}");

    a.run_once_ok();
    assert_eq!(a.main_commit(), b.main_commit());
    let tip = a.main_commit();
    assert_eq!(
        a.inner.git(a.repo(), &["show", &format!("{tip}:a1.txt")]),
        "a1"
    );
    assert_eq!(
        a.inner.git(a.repo(), &["show", &format!("{tip}:b1.txt")]),
        "b1"
    );
    assert_eq!(
        a.inner.git(a.repo(), &["show", &format!("{tip}:b2.txt")]),
        "b2"
    );
}

/// 场景 6c：让路退回排在队列里（被 pre-land hook 暂时挂在 pending）时再跑一轮：
/// 不重复排第二条让路退回，`status` 显示排着的让路退回；放行后退回落地并合入共有主干。
#[test]
fn scenario6_queued_yield_rollback_does_not_duplicate_and_shows_in_status() {
    let cluster = Cluster::new("s6-queued-yield", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    let wb = b.connect("wb");

    a.write(&wa, "shared.txt", "alpha first\nbase line 2\n");
    a.land(&wa);
    a.run_once_ok();

    b.write(&wb, "shared.txt", "beta conflict\nbase line 2\n");
    b.land(&wb);

    // 在乙装一个返回 pending 的 pre-land hook，让让路退回停在队列里。
    let hook = b.data_dir().join("hooks").join("pre-land");
    aigit_plugin_kit::testing::write_exec(
        &hook,
        "#!/bin/sh\nprintf '{\"decision\":\"pending\",\"message\":\"hold rollback for test\"}\\n'\nexit 0\n",
    );

    // 第 1 轮：排入 1 条让路退回，留在队列里。
    let rb1 = b.run_once_ok();
    assert_eq!(rb1["yielded"], true, "{rb1}");

    let q1 = b.request(&json!({"op": "queue"}));
    let entries1 = q1["entries"].as_array().unwrap();
    assert_eq!(entries1.len(), 1, "entries1={entries1:?}");
    assert_eq!(entries1[0]["kind"], "rollback");
    let entry_id = entries1[0]["entry"].as_i64().unwrap();

    // `aigit multi status`（JSON 与文字）显示排着的让路退回。
    let st = b.status_json();
    let pending = st["trunk"]["pending_yield_rollbacks"].as_array().unwrap();
    assert_eq!(pending.len(), 1, "pending={pending:?}");
    assert_eq!(pending[0]["entry"], entry_id);
    let rendered = aigit_multi::status::render(&st);
    assert!(rendered.contains("排着的让路退回"), "{rendered}");
    assert!(rendered.contains("让路退回正在排队"), "{rendered}");

    // 第 2 轮：队列里已有本机让路退回 -> 不再排第二条！
    let rb2 = b.run_once_ok();
    assert_eq!(rb2["yielded"], false, "{rb2}");
    let q2 = b.request(&json!({"op": "queue"}));
    assert_eq!(
        q2["entries"].as_array().unwrap().len(),
        1,
        "must not enqueue a second rollback: {q2}"
    );

    // 撤掉 hook 并跑 `aigit queue run` 放行退回提交，下一轮自动合入共有主干。
    std::fs::remove_file(&hook).unwrap();
    let qrun = b.inner.aigit_raw(
        b.repo(),
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(qrun.code, 0, "{} {}", qrun.out, qrun.err);

    let rb3 = b.run_once_ok();
    assert_eq!(rb3["merged_main"], true, "{rb3}");
    assert_eq!(rb3["pushed_main"], true, "{rb3}");
    assert_eq!(rb3["advanced_main"], true, "{rb3}");

    a.run_once_ok();
    assert_eq!(a.main_commit(), b.main_commit());
    assert_eq!(
        b.status_json()["trunk"]["pending_yield_rollbacks"],
        json!([])
    );
}
