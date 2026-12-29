//! #22（崩溃/损坏恢复/卸载清 todo、I/O 错误不洗白）、#23（实时配置问题/稳定 since/held/by_within/config 报错）
//! 与 #29（按文件与 todo 分键、话术不泄露内部术语）集成测试。

use crate::common::{self, CROSSCHECK, Lab, next_second};
use aigit_plugin_kit::aigit::MERGE_MAIN;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;

fn wire_path(dir: &Path) -> String {
    dir.canonicalize().unwrap().to_string_lossy().into_owned()
}

fn run_crosscheck_raw(lab: &Lab, args: &[&str]) -> std::process::Output {
    let aigit_exe = common::aigit_bin();
    let mut path = vec![lab.root.join("bin")];
    let keep = |dir: &Path| {
        !["aigit", "aigit-agent", "aigit-test"].iter().any(|name| {
            dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
                .is_file()
        })
    };
    path.extend(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).filter(|d| keep(d)),
    );
    let mut c = Command::new(CROSSCHECK);
    aigit_plugin_kit::testing::isolate_test_env(&mut c);
    c.current_dir(lab.repo())
        .args(args)
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("AIGIT_EXE", aigit_exe)
        .env("PATH", std::env::join_paths(path).unwrap());
    for k in [
        "AIGIT_DIR",
        "AIGIT_HOOK",
        "AIGIT_NESTED",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
    ] {
        c.env_remove(k);
    }
    c.output().unwrap()
}

/// 拆出 mock `aigit-agent` 日志中每条记录（一条可能跨多行）。
fn log_entries(lab: &Lab) -> Vec<String> {
    let raw = format!("\n{}", lab.agent_log());
    raw.split("\ncwd=")
        .skip(1)
        .map(|s| format!("cwd={s}"))
        .collect()
}

#[test]
fn per_file_keys_isolate_todo_from_note_and_omit_jargon() {
    let lab = Lab::new("tell-per-file");
    // 主干放两个函数：old_helper（将由在途改动删）和 landed_fn（将由先落地改动删）。
    let setup = lab.connect("setup");
    lab.write(
        &setup,
        "src/lib.rs",
        "pub fn old_helper() {}\npub fn landed_fn() {}\npub fn keep_me() {}\n",
    );
    lab.publish(&setup);
    lab.land(&setup);

    lab.install_mock_agent();
    let del_open = lab.connect("del_open");
    let del_landed = lab.connect("del_landed");
    let user = lab.connect("user");

    // user 先基于含两个函数的主干记下版本：src/a.rs 引用 old_helper，src/b.rs 引用 landed_fn。
    lab.write(&user, "src/a.rs", "fn use_a() {\n    old_helper();\n}\n");
    lab.write(&user, "src/b.rs", "fn use_b() {\n    landed_fn();\n}\n");
    lab.publish(&user);

    // del_landed 删 landed_fn 并先落地。
    lab.write(
        &del_landed,
        "src/lib.rs",
        "pub fn old_helper() {}\npub fn keep_me() {}\n",
    );
    let c_landed = lab.publish(&del_landed);
    let landed_commit = lab.land(&del_landed);

    // del_open 在途删 old_helper。
    lab.write(
        &del_open,
        "src/lib.rs",
        "pub fn landed_fn() {}\npub fn keep_me() {}\n",
    );
    let c_open = lab.publish(&del_open);

    lab.check();

    let entries = log_entries(&lab);
    assert_eq!(entries.len(), 1, "同一目录只发一批：{entries:?}");
    let (command, payload) = entries[0].split_once(" stdin=").unwrap();
    assert!(command.contains("args=tell --batch"), "{command}");
    let batch: Value = serde_json::from_str(payload).unwrap();
    assert_eq!(batch["protocol"], 1);
    let items: Vec<Vec<String>> = serde_json::from_value(batch["items"].clone()).unwrap();
    assert_eq!(items.len(), 2);
    let entries: Vec<_> = items.iter().map(|args| args.join(" ")).collect();
    let note_a = entries
        .iter()
        .find(|e| {
            e.contains(
                "--key aigit-crosscheck:note:src/a.rs --to-responsible --path src/a.rs --text",
            )
        })
        .unwrap_or_else(|| panic!("应为 src/a.rs 单独发 note 键：{entries:?}"));
    assert!(
        !note_a.contains("--todo"),
        "src/a.rs 仅未落地附注，不应被升级成 --todo：{note_a}"
    );
    assert!(
        !note_a.contains("src/b.rs"),
        "src/a.rs 附注不应混入 src/b.rs：{note_a}"
    );

    let todo_b = entries
        .iter()
        .find(|e| e.contains("--key aigit-crosscheck:todo:src/b.rs --to-responsible --todo --path src/b.rs --text"))
        .unwrap_or_else(|| panic!("应为 src/b.rs 单独发 todo 键：{entries:?}"));
    assert!(
        !todo_b.contains("src/a.rs"),
        "src/b.rs todo 不应混入 src/a.rs：{todo_b}"
    );
    assert!(
        todo_b.contains(MERGE_MAIN),
        "已落地 todo 应给出统一的 aigit merge / sync 指令：{todo_b}"
    );

    // 两条面向 agent 的话应写明对方目录与改动短号 / 主干提交短号，且不出现多余内部术语。
    assert!(
        note_a.contains(&format!("目录 del_open（{}）", &c_open[..8])),
        "未落地附注应指明对方目录与改动短号：{note_a}"
    );
    assert!(
        todo_b.contains(&format!("主干的 {}", &landed_commit[..8])),
        "已落地待办应写明主干提交短号：{todo_b}"
    );
    let _ = &c_landed;
    for msg in [note_a, todo_b] {
        for forbidden in ["改动", "版本", "队列"] {
            assert!(
                !msg.contains(forbidden),
                "面向 agent 的话不应包含 `{forbidden}`：{msg}"
            );
        }
    }
    // 同一次调用中第一项已交出、第二项失败时，仅第二项留待重发。
    lab.mock_agent_with_hook(r#"echo '{"ok":true,"protocol":1,"results":[{"ok":true,"key":"aigit-crosscheck:note:src/a.rs"},{"ok":false,"error":"state"}]}'
exit 0"#);
    lab.check();
    let status = lab.status();
    let held = status["held"].as_array().unwrap();
    assert_eq!(held.len(), 1, "{status}");
    assert_eq!(held[0]["key"], "aigit-crosscheck:todo:src/b.rs");
    assert_eq!(held[0]["reason"], "tell_failed");
    lab.install_mock_agent();
    lab.check();
    assert_eq!(lab.status()["held"], serde_json::json!([]));
}

#[test]
fn uninstall_clears_told_todos_before_removing_on_event() {
    let lab = Lab::new("uninstall-clears");
    lab.install_mock_agent();
    lab.crosscheck(&["install"]);

    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    lab.publish(&b);
    lab.land(&a);
    lab.check();

    let before = lab.agent_log();
    assert!(
        before
            .contains("args=tell --key aigit-crosscheck:todo:src/extra.rs --to-responsible --todo"),
        "{before}"
    );

    let u = lab.crosscheck(&["uninstall"]);
    assert_eq!(u["installed"], false, "{u}");
    let delta = &lab.agent_log()[before.len()..];
    assert!(
        delta.contains("args=tell --key aigit-crosscheck:todo:src/extra.rs --clear"),
        "uninstall 必须先撤掉所有已发 --todo：{delta}"
    );
    assert_eq!(lab.status()["installed"], false);
}

#[test]
fn uninstall_holds_lock_across_unregister_so_in_flight_on_event_does_not_retell() {
    use std::io::Write;
    use std::process::Stdio;
    let lab = Lab::new("uninstall-lock-race");
    lab.install_mock_agent();
    lab.crosscheck(&["install"]);
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    lab.publish(&b);
    lab.land(&a);
    lab.check();

    // 持住 `check.lock`，并发拉起 `uninstall` 与 `on-event`；放开后无论谁先拿到锁，
    // 卸载完最终都不得残留未撤清的 `--todo` 或 `held`。
    let lock_path = lab.data_dir().join("crosscheck").join("check.lock");
    let held_lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .unwrap();
    held_lock.lock().unwrap();

    let aigit_exe = common::aigit_bin();
    let mut un_cmd = lab.command(common::CROSSCHECK, &lab.repo());
    let un_child = un_cmd
        .env("AIGIT_EXE", aigit_exe)
        .args(["uninstall", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ev_cmd = lab.command(common::CROSSCHECK, &lab.repo());
    let mut ev_child = ev_cmd
        .env("AIGIT_EXE", aigit_exe)
        .arg("on-event")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    ev_child
        .stdin
        .take()
        .unwrap()
        .write_all(b"{\"kind\":\"version\"}\n")
        .unwrap();

    drop(held_lock);
    let limit = aigit_plugin_kit::testing::WAIT_LIMIT;
    let un_out = aigit_plugin_kit::testing::wait_child_output("uninstall", un_child, limit);
    let ev_out = aigit_plugin_kit::testing::wait_child_output("on-event", ev_child, limit);
    assert!(
        un_out.status.success(),
        "uninstall: {} {}",
        String::from_utf8_lossy(&un_out.stdout),
        String::from_utf8_lossy(&un_out.stderr)
    );
    assert!(
        ev_out.status.success(),
        "on-event: {} {}",
        String::from_utf8_lossy(&ev_out.stdout),
        String::from_utf8_lossy(&ev_out.stderr)
    );

    let log = lab.agent_log();
    let last_clear = log
        .rfind("args=tell --key aigit-crosscheck:todo:src/extra.rs --clear")
        .unwrap_or_else(|| panic!("expected --clear in log:\n{log}"));
    assert!(
        !log[last_clear..].contains("--todo"),
        "uninstall 之后并发 on-event 不得再补发 --todo：\n{log}"
    );
    assert_eq!(lab.status()["installed"], false);
    assert_eq!(lab.status()["held"], serde_json::json!([]));

    // 确定性验证：已卸载后滞后的 `on-event` 绝不重发 `--todo`。
    let before = lab.agent_log();
    let aigit_str = aigit_exe.to_str().unwrap();
    let late = lab.exec(
        common::CROSSCHECK,
        &lab.repo(),
        &["on-event"],
        &[("AIGIT_EXE", aigit_str)],
        Some(b"{\"kind\":\"version\"}\n"),
    );
    assert_eq!(late.code, 0, "late on-event failed: {}", late.err);
    assert_eq!(&lab.agent_log()[before.len()..], "");
}

#[test]
fn corrupt_state_recovers_persists_flag_and_clears_orphan_todos() {
    let lab = Lab::new("corrupt-recover");
    let b = lab.connect("b");
    let log_path = lab.root.join("agent.log");
    let mock_path = lab.root.join("bin").join("aigit-agent");
    // 假 agent：status --json 返回一个残留孤儿 todo 键，tell 记录日志并返回 ok。
    let status_json = serde_json::json!({
        "ok": true,
        "dirs": [{
            "dir": b.to_str().unwrap(),
            "held": [{
                "dir": b.to_str().unwrap(),
                "key": "aigit-crosscheck:todo:src/orphan.rs",
                "todo": true,
                "paths": ["src/orphan.rs"],
                "text": "old",
                "reason": "waiting",
                "since": 1
            }]
        }],
        "held": []
    });
    fs::write(
        &mock_path,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"status\" ]; then\n  printf '%s\\n' '{}'\n  exit 0\nfi\nprintf 'cwd=%s args=%s\\n' \"$PWD\" \"$*\" >> '{}'\nexit 0\n",
            status_json,
            log_path.display()
        ),
    )
    .unwrap();
    let _ = Command::new("chmod").arg("+x").arg(&mock_path).status();

    let state_dir = lab.repo().join(".git/aigit/crosscheck");
    fs::create_dir_all(&state_dir).unwrap();
    fs::write(state_dir.join("state.json"), "{truncated").unwrap();

    // 只读 status 应报 recovered=true，且不改写磁盘、不生成 state.json.bad。
    let st_before = lab.status();
    assert_eq!(st_before["recovered"], true, "{st_before}");
    assert!(
        !state_dir.join("state.json.bad").exists(),
        "只读 status 不应在无锁时挪走 state.json"
    );

    // 持锁 check 隔离坏文件、清理 agent 里残留的孤儿键，并持久化 recovered=true。
    lab.check();
    assert!(state_dir.join("state.json.bad").exists());
    let log = lab.agent_log();
    assert!(
        log.contains("args=tell --key aigit-crosscheck:todo:src/orphan.rs --clear"),
        "损坏恢复应主动清理孤儿 todo 键：{log}"
    );
    let st_after = lab.status();
    assert_eq!(
        st_after["recovered"], true,
        "recovered 标志必须持久化到新 state.json，不能被 #[serde(skip)] 抹掉：{st_after}"
    );
}

#[test]
fn io_error_reading_state_fails_without_wiping_state() {
    let lab = Lab::new("state-io-err");
    // 用同名目录制造跨平台可复现的 fs::read I/O 错误（非 NotFound、非损坏 JSON）。
    let state_file = lab.repo().join(".git/aigit/crosscheck/state.json");
    fs::create_dir_all(&state_file).unwrap();

    let st_out = run_crosscheck_raw(&lab, &["status", "--json"]);
    assert!(
        !st_out.status.success(),
        "I/O 读错时 status 必须报错而非静默当空：{}",
        String::from_utf8_lossy(&st_out.stdout)
    );
    let chk_out = run_crosscheck_raw(&lab, &["check", "--json"]);
    assert!(
        !chk_out.status.success(),
        "I/O 读错时 check 必须报错而非洗白历史：{}",
        String::from_utf8_lossy(&chk_out.stdout)
    );
    assert!(state_file.is_dir(), "I/O 错误时不应挪走或覆写 state.json");
}

#[test]
fn live_config_problems_stable_alarm_since_and_corrupt_git_config_error() {
    let lab = Lab::new("config-problems-and-errors");
    let r = lab.repo();
    lab.git(&r, &["config", "aigit-crosscheck.unique.bad.paths", "x/*"]);
    lab.git(&r, &["config", "aigit-crosscheck.unique.bad.pattern", "("]);

    lab.check();
    let st1 = lab.status();
    assert_eq!(st1["problems"].as_array().unwrap().len(), 1, "{st1}");
    let since1 = st1["alarms"][0]["since"].as_i64().unwrap();

    next_second();
    lab.check();
    let st2 = lab.status();
    assert_eq!(
        st2["alarms"][0]["since"].as_i64(),
        Some(since1),
        "同一规则问题的 alarm.since 不应随后续 check 漂移：{st2}"
    );

    // 修好规则后，不重跑 check，status 应立刻反映最新配置（不再滞后报警）。
    lab.git(
        &r,
        &["config", "aigit-crosscheck.unique.bad.pattern", "E\\d+"],
    );
    let st3 = lab.status();
    assert!(
        st3["problems"].as_array().unwrap().is_empty(),
        "修好配置后 status 应实时消除 problems：{st3}"
    );
    assert!(
        st3["alarms"].as_array().unwrap().is_empty(),
        "修好配置后 status 应实时消除 alarms：{st3}"
    );

    // 破坏 .git/config 语法：status 必须显式报错，不能静默吞错当无配置。
    let cfg_path = r.join(".git/config");
    let orig = fs::read_to_string(&cfg_path).unwrap();
    fs::write(&cfg_path, format!("{orig}\n[broken_section\n")).unwrap();
    let bad_out = run_crosscheck_raw(&lab, &["status", "--json"]);
    fs::write(&cfg_path, orig).unwrap();
    assert!(
        !bad_out.status.success(),
        ".git/config 损坏时不能静默当成无配置：{}",
        String::from_utf8_lossy(&bad_out.stdout)
    );
    let v: Value = serde_json::from_slice(&bad_out.stdout).unwrap_or(Value::Null);
    assert_eq!(v["ok"], false, "{v}");
}

#[test]
fn held_reports_no_agent_tell_failed_dir_gone_and_by_within_excludes_signature() {
    let lab = Lab::new("held-and-by-within");
    // 不安装 aigit-agent，触发 1 条名字命中 + 1 条签名命中。
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(
        &a,
        "src/lib.rs",
        "pub fn keep_me(x: u32) {\n    let _ = x;\n}\n",
    );
    lab.write(&a, "src/main.rs", "fn main() {\n    keep_me(1);\n}\n");
    lab.publish(&a);
    lab.write(
        &b,
        "src/extra.rs",
        "fn extra() {\n    old_helper();\n    keep_me();\n}\n",
    );
    lab.publish(&b);
    lab.land(&a);

    lab.check();
    let st = lab.status();
    // 1 条 name + 1 条 signature，但 by_within 只统计 name，不混入 signature。
    assert_eq!(st["summary"]["hits"], 2, "{st}");
    assert_eq!(
        st["summary"]["by_within"]["code"]["hits"], 1,
        "by_within 只应计名字命中，不含 signature：{st}"
    );

    // 未装 aigit-agent：记入 held，reason 为 no_agent。
    let held = st["held"].as_array().unwrap();
    assert_eq!(held.len(), 1, "同文件同 todo 合并为 1 条 held：{st}");
    assert_eq!(held[0]["reason"], "no_agent", "{held:?}");
    assert_eq!(held[0]["todo"], true, "{held:?}");
    assert_eq!(
        held[0]["key"], "aigit-crosscheck:todo:src/extra.rs",
        "{held:?}"
    );
    assert_eq!(held[0]["dir"], wire_path(&b), "{held:?}");
    let text_out = lab.crosscheck_text(&["status"]);
    assert!(
        text_out.contains("没交出去的话") && text_out.contains("no_agent"),
        "文本 status 应显示 held：{text_out}"
    );

    // 装了会失败的 aigit-agent：reason 变为 tell_failed。
    lab.install_always_failing_mock_agent();
    lab.check();
    let st_fail = lab.status();
    assert_eq!(st_fail["held"][0]["reason"], "tell_failed", "{st_fail}");

    // 删掉未排队的工作目录 b：先等后台 runner 结束再删目录并关掉已消失目录的改动，held 不再列它。
    lab.settle();
    fs::remove_dir_all(&b).unwrap();
    lab.aigit(&lab.repo(), &["ls"]);
    lab.check();
    let st_gone = lab.status();
    assert_eq!(
        st_gone["held"],
        serde_json::json!([]),
        "删掉未排队工作目录后改动已关，held 应清空：{st_gone}"
    );

    // 排队中的改动（`expect.queued: false` 保留为 open）删掉工作目录：改动仍开着且 dir.gone=true，
    // `held` 仍报告 `dir_gone` 且 `dir` 为 null。
    let c_del = lab.connect("c_del");
    let c_use = lab.connect("c_use");
    lab.write(
        &c_use,
        "src/extra_q.rs",
        "fn extra_q() {\n    keep_me(1);\n}\n",
    );
    let c_use_id = lab.publish(&c_use);
    lab.write(&c_del, "src/lib.rs", "pub fn other_fn() {}\n");
    lab.write(&c_del, "src/main.rs", "fn main() {\n    other_fn();\n}\n");
    lab.publish(&c_del);
    lab.land(&c_del);

    let hook = lab.repo().join(".git/aigit/hooks/pre-land");
    lab.write_exec(
        &hook,
        "#!/bin/sh\ncat > /dev/null\nprintf '{\"decision\":\"pending\",\"reason\":\"hold\"}\\n'\n",
    );
    lab.aigit_with_env(&c_use, &["land", "--no-wait"], &[("AIGIT_NO_RUNNER", "1")]);
    lab.settle();
    fs::remove_dir_all(&c_use).unwrap();

    lab.check();
    let st_q_gone = lab.status();
    let q_held = st_q_gone["held"].as_array().unwrap();
    assert_eq!(
        q_held.len(),
        1,
        "排队中删目录应记 1 条 dir_gone：{st_q_gone}"
    );
    assert_eq!(q_held[0]["change"], c_use_id.as_str(), "{q_held:?}");
    assert_eq!(q_held[0]["reason"], "dir_gone", "{q_held:?}");
    assert!(q_held[0]["dir"].is_null(), "{q_held:?}");
}
