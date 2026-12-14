//! #11（撤回 enqueued 过滤、行数波动不刷屏）、
//! #21（dir_gone / no_agent / tell_failed 错因区分）、
//! #30（未送达 split 重试、损坏静默重放清孤儿 todo、git 读错不误撤、锁超时、非法配置显式报错、扫描缓存）。

mod common;
use common::{Lab, lines};
use serde_json::json;
use std::fs;
use std::process::Command;
use std::time::Duration;

const NOTICE_BIG: &str = "aigit-bigfile:notice:src/big.rs";
const SPLIT: &str = "aigit-bigfile:split:src/big.rs";

fn small_limits(lab: &Lab) {
    lab.config("aigit-bigfile.warnLines", "5");
    lab.config("aigit-bigfile.maxLines", "10");
    lab.config("aigit-bigfile.docWarnLines", "3");
    lab.config("aigit-bigfile.docMaxLines", "6");
}

fn install_failing_agent(lab: &Lab) {
    let path = lab.root.join("bin").join("aigit-agent");
    let script = format!(
        "#!/bin/sh\n{{ for a in \"$@\"; do printf '%s\\037' \"$a\"; done; printf '\\036\\n'; }} >> '{}'\nexit 1\n",
        lab.root.join("agent.log").display()
    );
    fs::write(&path, script).unwrap();
    Command::new("chmod").arg("+x").arg(&path).status().unwrap();
}

#[test]
fn revert_enqueued_never_sends_split_todo_or_reactivates_change() {
    let lab = Lab::new("revert-enqueued");
    lab.mock_agent();
    small_limits(&lab);
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    let st_a = lab.aigit(&a, &["--json", "status"]);
    let change = st_a["status"]["change"]["id"].as_str().unwrap().to_string();
    let show = lab.aigit(&lab.repo(), &["--json", "show", &change]);
    let ver = show["version"]["commit"].as_str().unwrap().to_string();
    lab.aigit(&a, &["--json", "close"]);
    lab.deliver();

    let before = lab.agent_calls().len();
    lab.on_event(&[
        json!({
            "seq": 900_001,
            "time": 1_700_000_000,
            "kind": "enqueued",
            "change": change,
            "data": {"version": ver, "reverts": "abc12345"}
        }),
        json!({
            "seq": 900_002,
            "time": 1_700_000_001,
            "kind": "enqueued",
            "change": "",
            "data": {"version": "", "to": "def67890"}
        }),
    ]);

    assert_eq!(
        lab.agent_calls().len(),
        before,
        "revert / revert --to 的 enqueued 不应发拆分 --todo：{:?}",
        lab.agent_calls()
    );
    let raw = fs::read_to_string(lab.repo().join(".git/aigit/bigfile/state.json")).unwrap();
    let saved: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert!(
        saved["changes"].as_object().unwrap().is_empty(),
        "撤回 enqueued 不应把已关闭改动重新写回活跃表：{saved}"
    );
}

#[test]
fn line_count_jitter_does_not_re_tell() {
    let lab = Lab::new("jitter-dedup");
    lab.mock_agent();
    small_limits(&lab);
    let a = lab.connect("a");

    // 首次撑过上限（12 行）：发 1 次附注。
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    assert_eq!(lab.tells(NOTICE_BIG).len(), 1);

    // 继续加到 14 行、再拆文件中途减到 11 行（仍 > 10）：同文件同类别不刷屏重发。
    lab.publish(&a, "src/big.rs", &lines("x", 14));
    lab.publish(&a, "src/big.rs", &lines("x", 11));
    assert_eq!(
        lab.tells(NOTICE_BIG).len(),
        1,
        "行数小幅波动（12 -> 14 -> 11）不应重复发附注：{:?}",
        lab.tells(NOTICE_BIG)
    );
}

#[test]
fn held_reasons_distinguish_no_agent_tell_failed_and_dir_gone() {
    let lab = Lab::new("held-reasons");
    small_limits(&lab);
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));

    // 未装 aigit-agent：reason 是 no_agent。
    let st = lab.status();
    assert_eq!(st["held"][0]["reason"], "no_agent", "{st}");

    // 装了报错退出的 aigit-agent：reason 变为 tell_failed。
    install_failing_agent(&lab);
    lab.publish(&a, "src/big.rs", &lines("x", 13));
    let st = lab.status();
    assert_eq!(st["held"][0]["reason"], "tell_failed", "{st}");

    // 删掉工作目录后触发更新（由合成 version 事件模拟目录已消失）：reason 为 dir_gone 且 dir 为 null。
    let st_a = lab.aigit(&a, &["--json", "status"]);
    let change = st_a["status"]["change"]["id"].as_str().unwrap().to_string();
    let show = lab.aigit(&lab.repo(), &["--json", "show", &change]);
    let ver = show["version"]["commit"].as_str().unwrap().to_string();
    let base = show["version"]["base"].as_str().unwrap().to_string();
    fs::remove_dir_all(&a).unwrap();
    lab.on_event(&[json!({
        "seq": 900_010,
        "time": 1_700_000_010,
        "kind": "version",
        "change": change,
        "data": {"version": ver, "base": base}
    })]);
    let st = lab.status();
    assert_eq!(st["held"][0]["reason"], "dir_gone", "{st}");
    assert!(st["held"][0]["dir"].is_null(), "{st}");
}

#[test]
fn unsent_split_retries_on_next_enqueued_and_preserves_since() {
    let lab = Lab::new("split-retry");
    small_limits(&lab);
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    let st_a = lab.aigit(&a, &["--json", "status"]);
    let change = st_a["status"]["change"]["id"].as_str().unwrap().to_string();
    let show = lab.aigit(&lab.repo(), &["--json", "show", &change]);
    let ver = show["version"]["commit"].as_str().unwrap().to_string();

    // 首次入队时无 aigit-agent：记入 held。
    lab.on_event(&[json!({
        "seq": 900_020,
        "time": 1_700_000_020,
        "kind": "enqueued",
        "change": change,
        "data": {"version": ver}
    })]);
    let st1 = lab.status();
    let split1 = st1["held"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["key"] == SPLIT)
        .unwrap_or_else(|| panic!("应有挂起的 split：{st1}"));
    assert_eq!(split1["reason"], "no_agent", "{st1}");
    let since1 = split1["since"].as_i64().unwrap();

    // 仍无 agent 时再次 enqueued：since 不漂移。
    std::thread::sleep(Duration::from_millis(1100));
    lab.on_event(&[json!({
        "seq": 900_021,
        "time": 1_700_000_021,
        "kind": "enqueued",
        "change": change,
        "data": {"version": ver}
    })]);
    let st2 = lab.status();
    let split2 = st2["held"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["key"] == SPLIT)
        .unwrap();
    assert_eq!(split2["since"].as_i64(), Some(since1), "{st2}");

    // 装上 aigit-agent 后再次 enqueued：补送成功并从 held 移除。
    lab.mock_agent();
    lab.on_event(&[json!({
        "seq": 900_022,
        "time": 1_700_000_022,
        "kind": "enqueued",
        "change": change,
        "data": {"version": ver}
    })]);
    assert_eq!(lab.tells(SPLIT).len(), 1, "{:?}", lab.agent_calls());
    let st3 = lab.status();
    assert!(
        st3["held"]
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["key"] != SPLIT),
        "补送成功后不应继续留在 held：{st3}"
    );
}

#[test]
fn corrupt_state_replays_history_silently_and_clears_orphan_split() {
    let lab = Lab::new("corrupt-replay-split");
    lab.mock_agent();
    small_limits(&lab);
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    lab.land(&a);
    assert_eq!(lab.tells(SPLIT).len(), 1, "落地应已发过一次拆分 --todo");
    let calls_before_corrupt = lab.agent_calls().len();

    // 破坏 state.json。
    let dir = lab.repo().join(".git/aigit/bigfile");
    fs::write(dir.join("state.json"), "{corrupt").unwrap();

    // 随后把文件拆回上限以内：on-event 隔离坏文件、静默重放历史（绝不重发历史 --text）、并撤掉孤儿 split。
    lab.write(&a, "src/big2.rs", &lines("y", 6));
    lab.publish(&a, "src/big.rs", &lines("x", 6));
    assert!(dir.join("state.json.bad").exists());

    let new_calls = &lab.agent_calls()[calls_before_corrupt..];
    assert!(
        new_calls.iter().all(|c| !c.contains(&"--text".to_string())),
        "静默重放历史事件绝不能重发历史 --text：{new_calls:?}"
    );
    assert!(
        new_calls
            .iter()
            .any(|c| c.iter().any(|x| x == SPLIT) && c.contains(&"--clear".to_string())),
        "损坏恢复后文件缩回必须清理原先的 split --todo：{new_calls:?}"
    );
}

#[test]
fn corrupt_state_replays_only_history_before_the_incoming_batch() {
    let lab = Lab::new("corrupt-batch-boundary");
    lab.mock_agent();
    small_limits(&lab);
    let a = lab.connect("a");
    lab.publish(&a, "src/old.rs", &lines("old", 12));
    let old_key = "aigit-bigfile:notice:src/old.rs";
    assert_eq!(lab.tells(old_key).len(), 1);

    let b = lab.connect("b");
    lab.deliver();
    let env = [("AIGIT_NO_RUNNER", "1")];
    lab.write(&b, "src/big.rs", &lines("new", 12));
    lab.aigit_env(&b, &["--json", "publish"], &env);
    let history = lab.aigit_env(&lab.repo(), &["--json", "events", "--since", "0"], &env);
    let version = history["events"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|ev| ev["kind"] == "version")
        .unwrap();
    assert!(lab.tells(NOTICE_BIG).is_empty());

    let path = lab.data_dir().join("bigfile/state.json");
    fs::write(&path, "{corrupt").unwrap();
    let batch = [json!({"seq": 0}), json!({"seq": "bad"}), version.clone()];
    lab.on_event(&batch);
    lab.on_event(&batch);

    let state: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert!(state["recovered"].is_i64());
    assert_eq!(state["seq"], version["seq"]);
    assert!(state["files"]["src/old.rs"].is_object());
    assert!(state["files"]["src/big.rs"].is_object());
    assert_eq!(lab.tells(old_key).len(), 1);
    assert_eq!(lab.tells(NOTICE_BIG).len(), 1);
}

#[test]
fn still_over_does_not_clear_split_on_git_read_error() {
    let lab = Lab::new("git-err-guard");
    lab.mock_agent();
    small_limits(&lab);
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    lab.land(&a);
    assert_eq!(lab.tells(SPLIT).len(), 1);

    // 注入指向不存在提交号的 landed 事件：repo.entry 必须报 git 错，still_over 保持 true 不误撤。
    lab.on_event(&[json!({
        "seq": 900_030,
        "time": 1_700_000_030,
        "kind": "landed",
        "change": "other",
        "data": {"main": "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"}
    })]);
    assert_eq!(
        lab.tells(SPLIT).len(),
        1,
        "git 读取失败时绝不能误判为不超限并撤掉有效的 --todo：{:?}",
        lab.tells(SPLIT)
    );
}

#[test]
fn invalid_config_and_lock_timeout_and_readonly_scan_cache() {
    let lab = Lab::new("cfg-lock-cache");
    // 1. 正常状态会写 scan-cache.json，换配置后缓存自动失效。
    lab.config("aigit-bigfile.warnLines", "5");
    let a = lab.connect("a");
    lab.publish(&a, "src/mid.rs", &lines("m", 8));
    lab.land(&a);
    let st1 = lab.status();
    assert!(
        st1["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"] == "src/mid.rs"),
        "{st1}"
    );
    let cache_path = lab.repo().join(".git/aigit/bigfile/scan-cache.json");
    assert!(cache_path.is_file(), "status 应写入 scan-cache.json");
    // 调高阈值到 20 行：配置指纹变化，缓存自动失效。
    lab.config("aigit-bigfile.warnLines", "20");
    let st2 = lab.status();
    assert!(
        st2["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["path"] != "src/mid.rs"),
        "阈值提高后缓存应失效：{st2}"
    );

    // 2. 缓存路径不可写（用同名目录占位，跨平台）：只读 status 仍正常返回结果。
    let _ = fs::remove_file(&cache_path);
    fs::create_dir_all(&cache_path).unwrap();
    let st3 = lab.status();
    assert_eq!(
        st3["ok"], true,
        "scan-cache 不可写时 status 仍应降级成功：{st3}"
    );
    fs::remove_dir(&cache_path).unwrap();

    // 3. 状态锁超时显式返回 busy 错误；同时验证进程内 `status::collect` 使用本次编出的 `aigit`。
    let repo = aigit_bigfile::git::Repo::discover(&lab.repo()).unwrap();
    let inproc_st = aigit_bigfile::status::collect(&repo).unwrap();
    assert_eq!(inproc_st["ok"], true, "{inproc_st}");
    assert_eq!(
        aigit_plugin_kit::aigit::exe(),
        lab.aigit.as_os_str(),
        "进程内 aigit::exe() 必须指向本次编出的 aigit"
    );
    let _held_lock = aigit_bigfile::state::lock(&repo).unwrap();
    let err = aigit_bigfile::state::lock_with_timeout(&repo, Duration::from_millis(60))
        .err()
        .expect("锁被占用时应超时返回错误");
    assert_eq!(err.code, "busy", "{err:?}");
    drop(_held_lock);

    // 4. 非法数字和 days=0 显式返回 config 错误，不静默回退。
    lab.config("aigit-bigfile.days", "0");
    let r = lab.bigfile(&["status", "--json"]);
    assert_ne!(r.code, 0, "days=0 必须报错：{}", r.out);
    assert_eq!(r.json["error"], "config", "{}", r.out);

    lab.config("aigit-bigfile.days", "14");
    lab.config("aigit-bigfile.maxLines", "not-a-number");
    let r = lab.bigfile(&["status", "--json"]);
    assert_ne!(r.code, 0, "非法数字配置必须报错：{}", r.out);
    assert_eq!(r.json["error"], "config", "{}", r.out);
}
