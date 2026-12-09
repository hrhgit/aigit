//! 回归 Lean `upformal4` 第 22 条（`older_resent_lands_denied`）：
//! - 请求因比服务器在排版本旧（`older`/`replaced`）而记入 `denials` 后，即便更新版本被退回，
//!   阶段 B 也不再重送它，服务器不会落地它；
//! - `State::denial_for` 是唯一判定入口，阶段 B、`pre-land(land)`、取消与 `status` 共用；
//! - `state.db` 丢失时 `denials` 一并丢失，`pre-land` 不再拒、阶段 B 正常重送，两边一致。

mod common;

use aigit_plugin_kit::git::Git;
use common::{World, aigit_bin, write_exec};
use serde_json::json;
use std::path::Path;

fn write_fail_retry_wrapper(w: &World) -> std::path::PathBuf {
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

#[test]
fn counterexample_22_older_denial_is_not_resent_after_newer_version_rejected() {
    let w = World::new("upformal4-22-older");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "older-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    w.sync(&a);

    // 本机排队落 v1（停在 waiting）。
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "waiting");

    // 发布新版 v2 并推送到服务器、直接在服务器排 v2（此时 v1 尚未送到服务器）。
    let v2 = w.edit(&a, "f0.txt", 2, "newer-v2")["published"]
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

    // 第 1 轮同步（模拟写下 denials 后本机 retry 失败/未执行）：v1 被服务器判太旧（replaced），
    // `denials` 记下拒绝原因，本机条目仍停在 waiting。
    let fail_retry = write_fail_retry_wrapper(&w);
    let out1 = w
        .cmd(Path::new(common::UPSTREAM), &a.repo)
        .env("AIGIT_EXE", &fail_retry)
        .args(["--json"])
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "{}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert_eq!(w.local_entries(&a)[0]["state"], "waiting");

    // 服务器上的新版 v2 被 hook 退回，随后放开 hook。
    w.deny(true);
    w.server_queue_run();
    w.deny(false);
    let srv_q_before = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(srv_q_before, 1);

    // 第 2 轮同步：阶段 B 读到 denials 必须跳过重送，服务器不得新增 v1 排队项，更不得落地 v1。
    w.sync(&a);
    let srv_q_after = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(
        srv_q_after, srv_q_before,
        "第 22 条：已有 denials 记录的 v1 在 v2 被退回后绝不能在阶段 B 重送进服务器队列"
    );
    w.server_queue_run();
    assert!(w.server_landings().is_empty(), "被拒的旧版 v1 绝不能落地");
    w.local_queue_run(&a);
    assert_eq!(w.local_entries(&a)[0]["state"], "rejected");
}

#[test]
fn counterexample_22_unified_denial_and_state_db_loss() {
    let w = World::new("upformal4-22-unified");
    let a = w.machine("alpha");
    let v1 = w.edit(&a, "f0.txt", 1, "unified-denial-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    w.sync(&a);

    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e1 = w.local_entries(&a)[0].clone();
    let e1_id = e1["entry"].as_i64().unwrap();
    let mid = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let git_a = Git::discover(&a.repo, false).unwrap();

    // 以现行请求号写入 denials；旧格式请求号从未写入过本机表，不再匹配。
    let rid = format!("up/{mid}/{e1_id}/land/{v1}");
    let legacy_rid = format!("up/{mid}/{e1_id}/{v1}");
    let st = aigit_upstream::local::State::open(&git_a.data_dir).unwrap();
    st.set_denial(&legacy_rid, "死旧号").unwrap();
    let ask = aigit_upstream::up::LocalAsk::from_json(&e1).unwrap();
    assert!(
        st.denial_for(&mid, &ask).unwrap().is_none(),
        "本机 denials 不应再匹配从未写入过的旧格式请求号"
    );
    st.clear_denial(&legacy_rid).unwrap();
    st.set_denial(&rid, "版本太旧").unwrap();
    drop(st);

    // 1. status 认出 denied。
    let status_out = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(
        status_out["requests"][0]["state"], "denied",
        "status 应经统一函数认出 denials：{status_out}"
    );

    // 2. pre-land(stage="land") 认出 Deny。
    let land_in = json!({
        "stage": "land",
        "machine": mid,
        "entry": e1_id,
        "change": {"id": e1["change"]},
        "version": v1,
    });
    assert!(matches!(
        aigit_upstream::land::pre_land(&git_a, &land_in).unwrap(),
        aigit_upstream::land::Decision::Deny(_)
    ));

    // 3. 阶段 B 同步不重送（用失败的 retry 包装让条目保持 waiting，以便接着测 cancel）。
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
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"],
        json!([]),
        "阶段 B 应经统一函数认出 denials 不重送"
    );

    // 4. pre-land(stage="cancel") 即使断网也直接认出 denials 放行。
    let good_url = w.git(&a.repo, &["config", "remote.origin.url"]);
    w.git(
        &a.repo,
        &["config", "remote.origin.url", "/no/such/server.git"],
    );
    let mut cancel_in = e1.clone();
    cancel_in["stage"] = json!("cancel");
    cancel_in["machine"] = json!(mid);
    assert_eq!(
        aigit_upstream::land::pre_land(&git_a, &cancel_in).unwrap(),
        aigit_upstream::land::Decision::Allow,
        "pre_land_cancel 应经统一函数认出 denials 直接放行"
    );
    w.git(&a.repo, &["config", "remote.origin.url", &good_url]);

    // 5. `state.db` 丢失时 denials 一起丢：pre-land 不再拒、阶段 B 正常重送并在服务器落地。
    for name in ["state.db", "state.db-wal", "state.db-shm"] {
        let _ = std::fs::remove_file(git_a.data_dir.join("upstream").join(name));
    }
    assert!(matches!(
        aigit_upstream::land::pre_land(&git_a, &land_in).unwrap(),
        aigit_upstream::land::Decision::Pending { .. }
    ));
    w.sync(&a);
    w.server_queue_run();
    w.sync(&a);
    assert_eq!(w.server_landings(), vec![v1]);
    assert_eq!(w.local_entries(&a)[0]["state"], "landed");
}
