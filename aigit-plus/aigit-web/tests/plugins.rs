//! 跨插件联调：用真的 `aigit-test` 和 `aigit-crosscheck` 验证 `aigit-web` 的 JSON 契约。

mod common;

use common::{Lab, get_json};
use serde_json::{Value, json};

fn wait_landed(lab: &Lab, entry_id: i64) -> Value {
    let repo = lab.repo();
    let entry_req = json!({"op": "entry", "entry": entry_id}).to_string();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let (_, entry) = lab.try_aigit(&repo, &["request"], Some(&entry_req));
        let st = entry["state"].as_str().unwrap_or("");
        if !matches!(st, "queued" | "asking" | "landing") || std::time::Instant::now() >= deadline {
            return entry;
        }
        if st == "queued" {
            let _ = lab.aigit(&repo, &["queue", "run"]);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// 真实 `aigit-test` 报出带对象 `culprit` 的失败时，`aigit-web` 正确识别归因落地、
/// 开放改动的 `fixer`（不误报 `tests_failing` 决策），以及关闭改动后的 `tests_failing` 决策。
#[test]
fn real_aigit_test_culprit_object_populates_culprit_landing_and_fixer() {
    let lab = Lab::new("real-test");
    lab.real_plugin("aigit-test", "aigit-test");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.readSet", "false"]);
    lab.git(&repo, &["config", "aigit-test.graphCheck", "false"]);
    lab.git(&repo, &["config", "aigit-test.cmd", "test ! -f broken"]);
    lab.aigit(&repo, &["test", "install"]);
    // 先在好主干上跑通一次，建立 last_passed 基线，二分才能定位 culprit。
    let (ok, first) = lab.try_aigit(&repo, &["test", "run"], None);
    assert!(ok, "初始测试应通过：{first}");

    // 落地一个破坏测试的改动，并保持改动开放（再改一行发第二版，不关改动）。
    let a = lab.connect("a");
    lab.write(&a, "broken", "oops\n");
    let a_change = lab.publish(&a);
    let (ok, landed) = lab.try_aigit(&a, &["land"], None);
    assert!(ok, "land 失败：{landed}");
    let culprit_commit = lab.git(&repo, &["rev-parse", "refs/aigit/main"]);
    // `aigit land` 后目录没有未落地改动会自动关掉改动，先确认它在 closed 态时的决策。
    let (ok, run_fail) = lab.try_aigit(&repo, &["test", "run"], None);
    assert!(!ok, "破坏后测试应失败：{run_fail}");

    let raw_test = lab.aigit(&repo, &["test", "status"]);
    assert!(
        raw_test["failures"][0]["culprit"].is_object(),
        "真实 aigit-test 输出对象 culprit：{raw_test}"
    );
    assert_eq!(raw_test["failures"][0]["culprit"]["commit"], culprit_commit);

    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    assert_eq!(state["main"]["tests"]["state"], "fail", "{state}");
    let f0 = &state["main"]["tests"]["failures"][0];
    let cl = &f0["culprit_landing"];
    assert_eq!(cl["commit"], culprit_commit, "{state}");
    assert_eq!(cl["change"]["change"], a_change, "{cl}");
    assert_eq!(cl["external"], false, "{cl}");
    assert_eq!(cl["fixer"], Value::Null, "已关闭改动无 fixer：{cl}");
    let dec = state["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"] == "tests_failing")
        .expect("改动已关闭时应有 tests_failing 决策卡");
    assert!(
        dec["title"]
            .as_str()
            .unwrap()
            .contains(&culprit_commit[..8]),
        "决策卡应指明坏在 culprit 提交，而不是“还没找到”：{dec}"
    );

    // 停掉并验证“改动仍开放时认出 fixer 且不误报 tests_failing”：先修好主干，再由 b 弄坏并保持 b 开放。
    let _ = lab.web(&["stop"]);
    let fix = lab.connect("fix");
    std::fs::remove_file(fix.join("broken")).unwrap();
    assert!(lab.try_aigit(&fix, &["land"], None).0);
    assert!(lab.try_aigit(&repo, &["test", "run"], None).0);

    let b = lab.connect("b");
    lab.write(&b, "keep-open.txt", "wip\n");
    lab.write(&b, "broken", "still broken\n");
    let b_change = lab.publish(&b);
    let b_ver = lab.aigit(&repo, &["show", &b_change])["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    // 再多改一行未落地内容，避免落地后 `catch_up` 把改动自动关掉（#30）。
    lab.write(&b, "keep-open.txt", "wip-2\n");
    let _ = lab.publish(&b);
    let enq = json!({"op": "enqueue", "change": b_change, "version": b_ver, "message": "break"});
    let (ok, enq_out) = lab.try_aigit(&repo, &["request"], Some(&enq.to_string()));
    assert!(ok, "enqueue 失败：{enq_out}");
    let _ = lab.aigit(&repo, &["queue", "run"]);
    let entry = wait_landed(&lab, enq_out["entry"].as_i64().unwrap());
    assert_eq!(entry["state"], "landed", "b 应落地成功：{entry}");
    let culprit2 = lab.git(&repo, &["rev-parse", "refs/aigit/main"]);
    let (ok, run_fail2) = lab.try_aigit(&repo, &["test", "run"], None);
    assert!(!ok, "b 落地后测试应失败：{run_fail2}");

    let addr = lab.start();
    let state2 = get_json(addr, "/api/state");
    let cl2 = &state2["main"]["tests"]["failures"][0]["culprit_landing"];
    assert_eq!(cl2["commit"], culprit2, "{state2}");
    assert_eq!(cl2["change"]["change"], b_change, "{cl2}");
    assert_eq!(
        cl2["fixer"]["change"], b_change,
        "开放改动应为 fixer：{cl2}"
    );
    assert!(
        state2["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["kind"] != "tests_failing"),
        "有人在修时不该误报 tests_failing：{state2}"
    );
}

/// 真实 `aigit-crosscheck` 输出 `other: null`（命中主干初始文件里的唯一编号）以及
/// `other` 指向已落地并关闭的改动时，`aigit-web` 正确映射 `b: null` 和补全已关闭改动摘要。
#[test]
fn real_aigit_crosscheck_null_other_and_closed_other_are_rendered_cleanly() {
    let lab = Lab::new("real-cc");
    lab.real_plugin("aigit-crosscheck", "aigit-crosscheck");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.machineName", "devbox"]);
    lab.git(
        &repo,
        &["config", "aigit-crosscheck.unique.err.paths", "errors.txt"],
    );
    lab.git(
        &repo,
        &["config", "aigit-crosscheck.unique.err.pattern", "E[0-9]{3}"],
    );
    lab.git(&repo, &["config", "aigit-crosscheck.unique.err.in", "line"]);
    lab.git(&repo, &["config", "aigit-crosscheck.tell", "false"]);
    lab.aigit(&repo, &["crosscheck", "install"]);

    // 1. 直接在主干初始提交放 E100（无 Aigit-Change trailer），制造 other: null。
    let seed = lab.connect("seed");
    lab.write(&seed, "errors.txt", "E100 base\n");
    lab.git(&seed, &["add", "errors.txt"]);
    lab.git(&seed, &["commit", "-q", "-m", "seed E100"]);
    let seed_commit = lab.git(&seed, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["update-ref", "refs/aigit/main", &seed_commit]);
    lab.git(&repo, &["checkout", "-q", "main"]);
    lab.git(&repo, &["reset", "-q", "--hard", &seed_commit]);

    // 2. 改动 a 在主干上落地 E200 并关闭。
    let a = lab.connect("a");
    lab.write(&a, "errors.txt", "E100 base\nE200 from a\n");
    let a_change = lab.publish(&a);
    let (ok, r) = lab.try_aigit(&a, &["land"], None);
    assert!(ok, "a land 失败：{r}");

    // 3. 改动 b 同时撞上主干的 E100（other: null）和已关闭的改动 a 的 E200（other: a_change）。
    let b = lab.connect("b");
    // 先把 b 退回 seed_commit 作为基线，这样 E200 才在 b.origin..main 区间内被认出为改动 a。
    lab.git(&b, &["reset", "-q", "--hard", &seed_commit]);
    lab.write(&b, "errors.txt", "E100 base\nE100 dup\nE200 dup\n");
    let b_change = lab.publish(&b);
    let (ok, cc_out) = lab.try_aigit(&repo, &["crosscheck", "check"], None);
    assert!(ok, "crosscheck check 失败：{cc_out}");

    let raw_cc = lab.aigit(&repo, &["crosscheck", "status"]);
    let raw_hits = raw_cc["hits"].as_array().unwrap();
    assert!(
        raw_hits
            .iter()
            .any(|h| h["key"] == "E100" && h["other"].is_null()),
        "真实 crosscheck 应对主干原生项输出 other: null：{raw_cc}"
    );
    assert!(
        raw_hits
            .iter()
            .any(|h| h["key"] == "E200" && h["other"] == a_change.as_str()),
        "真实 crosscheck 应对已落地项输出 other = a_change：{raw_cc}"
    );

    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    let cc = state["crosscheck"].as_array().expect("crosscheck 数组");
    let h100 = cc
        .iter()
        .find(|h| h["key"] == "E100")
        .unwrap_or_else(|| panic!("应有 E100 命中：{state}"));
    assert_eq!(h100["a"]["change"], b_change);
    assert_eq!(h100["b"], Value::Null, "other: null 应为 null：{h100}");

    let h200 = cc
        .iter()
        .find(|h| h["key"] == "E200")
        .unwrap_or_else(|| panic!("应有 E200 命中：{state}"));
    assert_eq!(h200["a"]["change"], b_change);
    assert_eq!(h200["b"]["change"], a_change);
    assert!(
        h200["b"]["title"].as_str().is_some_and(|t| !t.is_empty()),
        "已关闭改动应从主干落地补全标题：{h200}"
    );
    assert!(
        h200["b"]["who_text"]
            .as_str()
            .is_some_and(|w| w.contains("devbox")),
        "已关闭改动应从主干落地补全三段名字：{h200}"
    );
}

/// 回归 S14：服务器仓未跑 `aigit upstream install --server`（`status --json` 返回 `installed: false`，
/// 但已有 `mail.db` 异常信）时，`aigit-web` 不得因 `installed: false` 判为 `missing` 吞掉警报。
#[test]
fn real_aigit_upstream_uninstalled_server_with_mail_alarm_surfaces_in_web() {
    let lab = Lab::new("real-upstream-s14");
    lab.real_plugin("aigit-upstream", "aigit-upstream");
    let repo = lab.repo();

    // 通过 `aigit request` 记一个远端机器的改动，再用真实 `aigit upstream at` 投一封信，
    // 并经 `aigit upstream serve` 把它回报为 `aborted`，全程不跑 `install --server`。
    let w1 = lab.connect("w1");
    let main = lab.git(&repo, &["rev-parse", "refs/aigit/main"]);
    lab.write(&w1, "far.txt", "hello\n");
    lab.git(&w1, &["add", "-A"]);
    let tree = lab.git(&w1, &["write-tree"]);
    let far_change = "0123456789abcdef0123456789abcdef";
    let msg = format!("from afar\n\nAigit-Change: {far_change}\n");
    let commit = lab.git(&w1, &["commit-tree", &tree, "-p", &main, "-m", &msg]);
    let pub_req = json!({
        "op": "publish",
        "change": far_change,
        "commit": commit,
        "dir": {"machine": "m-remote-1", "path": "/remote/wt", "git_dir": "worktrees/w1", "id": "r1"},
    });
    let (ok, pub_out) = lab.try_aigit(&repo, &["request"], Some(&pub_req.to_string()));
    assert!(ok, "publish 失败：{pub_out}");

    // 先经 `aigit upstream serve` 做一次 `hello` 建立未装 `--server` 的旧服务器状态，
    // 再用真实 `aigit upstream at` 投一封信并回报为 `aborted`，全程不跑 `install --server`。
    let hello_line = json!({
        "call": 1, "op": "hello", "machine": "m-remote-1", "since": null, "site": "remote:/wt"
    })
    .to_string();
    let (ok, _) = lab.try_aigit(
        &repo,
        &["upstream", "serve", repo.to_str().unwrap()],
        Some(&format!("{hello_line}\n")),
    );
    assert!(ok, "serve hello 失败");

    let (ok, put_out) = lab.try_aigit(&repo, &["upstream", "at", far_change, "--", "status"], None);
    assert!(ok, "upstream at 失败：{put_out}");
    let id = put_out["mail"].as_i64().expect("mail id");

    // 经 `aigit upstream serve` 回报为 aborted（全程纯 CLI/协议，无私有库依赖）。
    let done_line = json!({
        "call": 2, "op": "mail_done", "mail": id, "state": "aborted", "result": "interrupted"
    })
    .to_string();
    let (ok, _) = lab.try_aigit(
        &repo,
        &["upstream", "serve", repo.to_str().unwrap()],
        Some(&format!("{hello_line}\n{done_line}\n")),
    );
    assert!(ok, "serve mail_done 失败");

    let raw = lab.aigit(&repo, &["upstream", "status"]);
    assert_eq!(raw["installed"], false, "未 install --server：{raw}");
    assert_eq!(raw["role"], "server", "已有 mail.db 应认成 server：{raw}");

    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    let up_plugin = state["plugins"]
        .as_array()
        .and_then(|l| l.iter().find(|p| p["name"] == "upstream"))
        .unwrap_or_else(|| panic!("应列出 upstream 插件：{state}"));
    assert_eq!(
        up_plugin["state"], "ok",
        "S14：有异常信/服务器角色的 upstream 不得被 web 判为 missing：{state}"
    );
    assert!(
        state["alarms"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x["kind"] == format!("mail:aborted:{id}"))),
        "S14：aigit-web 必须展示未 install --server 裸服务器的 mail:aborted 警报：{state}"
    );
}

/// 回归：服务已启动且 `watch.rs` 的 `aigit events --wait` 已跑起来之后，再把 `aigit-gate`
/// 放进 `aigit.pluginPath`；`watch` 醒来踢起的 `aigit queue run` 照样找得到 `aigit-gate`。
#[test]
fn watch_events_kick_queue_run_uses_plugin_path() {
    let lab = Lab::new("watch-plugin-path");
    let repo = lab.repo();
    let extra_gate = lab.root.join("extra-gate");
    let ran_flag = lab.root.join("watch-gate-ran.txt");
    lab.write_exec(
        extra_gate.join("aigit-gate"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\npre-land) cat > /dev/null; echo ok > '{}'; echo '{{\"decision\":\"allow\"}}' ;;\nstatus|--json) echo '{{\"ok\":true,\"installed\":true,\"alarms\":[],\"held\":[]}}' ;;\n*) cat > /dev/null ;;\nesac\n",
            ran_flag.display()
        ),
    );
    lab.aigit(&repo, &["plugin", "add", "gate", "--pre-land"]);
    // 关闭定时刷新，确保只由 watch.rs 的 `aigit events` 醒来 kick 队列。
    lab.git(&repo, &["config", "aigit-web.refresh", "0"]);

    let a = lab.connect("a");
    lab.write(&a, "watched.txt", "hello from watch\n");
    lab.publish(&a);

    let _addr = lab.start();
    // 等 watch 线程进入 `aigit events --wait 30` 之后再写 `aigit.pluginPath`。
    std::thread::sleep(std::time::Duration::from_millis(200));
    lab.git(
        &repo,
        &[
            "config",
            "--add",
            "aigit.pluginPath",
            extra_gate.to_str().unwrap(),
        ],
    );

    // 用 AIGIT_NO_RUNNER=1 入队且不自己起 queue run，完全靠 watch 里的 `aigit events` 醒来 kick。
    let no_runner = [("AIGIT_NO_RUNNER", "1")];
    let enq = lab.exec(
        &lab.aigit,
        &a,
        &["land", "--no-wait", "--json"],
        &no_runner,
        None,
    );
    assert_eq!(enq.code, 0, "入队失败：{} {}", enq.out, enq.err);
    let entry_id = enq.json["entry"]["entry"]
        .as_i64()
        .unwrap_or_else(|| panic!("缺 entry id：{}", enq.out));

    let ask = json!({"op": "entry", "entry": entry_id}).to_string();
    let final_entry = aigit_plugin_kit::testing::wait_for_ok(
        "watch 醒来踢起的 queue run 经 aigit.pluginPath 完成落地",
        || {
            let res = lab.exec(
                &lab.aigit,
                &repo,
                &["request", "--json"],
                &no_runner,
                Some(ask.as_bytes()),
            );
            let st = res.json["state"].as_str().unwrap_or("");
            if matches!(st, "queued" | "asking" | "landing") {
                Err(format!("state={st} {}", res.json))
            } else {
                Ok(res.json)
            }
        },
    );
    assert_eq!(
        final_entry["state"], "landed",
        "watch 醒来 kick 起的 queue run 应通过 aigit.pluginPath 找到 aigit-gate：{final_entry}"
    );
    assert!(
        ran_flag.exists(),
        "aigit-gate 应被 watch 醒来 kick 起的 queue run 实际执行"
    );
}
