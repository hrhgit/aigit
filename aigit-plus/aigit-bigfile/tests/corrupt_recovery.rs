//! 损坏状态跨中断恢复的确定性回归：
//! - 损坏 `state.json` 隔离为 `state.json.bad` 后，在完整历史重放提交前不得写入空/部分 `state.json`；
//! - 隔离后立即退出、重放超过 50 条事件中途失败、以及 `--clear` 期间被终止时，下一次调用仍能识别
//!   未完成恢复并重新重放，恢复完整游标与拆分待办，不重发历史 `--text`；
//! - 完整恢复落盘后，即使残留 `state.json.bad`，常规只读与加锁也不会误触发重放。
//!
//! 平台说明：隔离边界中断恢复测试跨平台运行；涉及 POSIX `sh` 屏障或假 `aigit` 的跨进程中断测试按
//! `#[cfg(unix)]` 编入。

use crate::common::{Lab, lines};
use serde_json::Value;
use std::fs;

#[cfg(unix)]
use crate::common::{aigit_bin, bigfile_bin};
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Child, Stdio};

const SPLIT_BIG: &str = "aigit-bigfile:split:src/big.rs";

fn small_limits(lab: &Lab) {
    lab.config("aigit-bigfile.warnLines", "5");
    lab.config("aigit-bigfile.maxLines", "10");
    lab.config("aigit-bigfile.docWarnLines", "3");
    lab.config("aigit-bigfile.docMaxLines", "6");
}

fn read_state_json(lab: &Lab) -> Value {
    let raw = fs::read_to_string(lab.data_dir().join("bigfile/state.json")).unwrap();
    let mut state: Value = serde_json::from_str(&raw).unwrap();
    let progress = lab.aigit(
        &lab.repo(),
        &["--json", "fix", "status", "--source", "bigfile"],
    );
    for note in progress["notifications"].as_array().unwrap() {
        if note["todo"] == true {
            let change = note["culprit_change"].as_str().unwrap();
            let path = note["paths"][0].as_str().unwrap();
            state["changes"][change]["splits"][path]["sent"] =
                Value::Bool(note["sent"].as_bool().unwrap());
        }
    }
    state
}

#[cfg(unix)]
struct KillGuard {
    child: Option<Child>,
    release: PathBuf,
}

#[cfg(unix)]
impl KillGuard {
    fn kill_and_wait(mut self) {
        let _ = fs::write(&self.release, "release\n");
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(unix)]
impl Drop for KillGuard {
    fn drop(&mut self) {
        let _ = fs::write(&self.release, "release\n");
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn corrupt_state_interrupted_after_quarantine_recovers_full_cursor_and_splits() {
    let lab = Lab::new("corrupt-interrupt-boundary");
    lab.mock_agent();
    small_limits(&lab);

    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    lab.land(&a);
    assert_eq!(lab.tells(SPLIT_BIG).len(), 1, "落地应已发过一次拆分 --todo");

    let before = read_state_json(&lab);
    let expected_seq = before["seq"].as_i64().unwrap();
    assert!(expected_seq > 0, "{before}");
    let changes_before = before["changes"].as_object().unwrap();
    assert_eq!(
        changes_before.len(),
        1,
        "应保留已关闭改动的活跃拆分待办：{before}"
    );
    let change_id = changes_before.keys().next().unwrap().clone();
    assert_eq!(
        before["changes"][&change_id]["splits"]["src/big.rs"]["sent"], true,
        "{before}"
    );
    let calls_before_corrupt = lab.agent_calls().len();

    // 破坏 state.json，并在“隔离已完成、重放未提交”的边界模拟进程退出。
    let dir = lab.data_dir().join("bigfile");
    fs::write(dir.join("state.json"), "{corrupt").unwrap();
    let repo = aigit_bigfile::git::Repo::discover(&lab.repo()).unwrap();
    {
        let locked = aigit_bigfile::state::lock(&repo).unwrap();
        assert!(locked.quarantined, "损坏状态首次加锁应标记 quarantined");
        assert!(
            dir.join("state.json.bad").exists(),
            "坏文件应已隔离为 state.json.bad"
        );
        assert!(
            !dir.join("state.json").exists(),
            "重放完成前不得提交空 state.json"
        );
    }
    assert!(!dir.join("state.json").exists());
    assert!(dir.join("state.json.bad").exists());

    // 未提交恢复前的只读检查不得写盘，但仍能识别处于恢复态。
    let ro = aigit_bigfile::state::read(&repo).unwrap();
    assert!(ro.recovered.is_some());
    assert!(!dir.join("state.json").exists());

    // 第二次运行真实插件入口：识别未完成恢复，重放完整历史并提交完整状态。
    lab.on_event(&[]);
    assert!(dir.join("state.json").exists());
    let recovered = read_state_json(&lab);
    assert!(recovered["recovered"].is_i64(), "{recovered}");
    assert_eq!(
        recovered["seq"], expected_seq,
        "第二次运行必须恢复完整游标：{recovered}"
    );
    let split = &recovered["changes"][&change_id]["splits"]["src/big.rs"];
    assert_eq!(split["sent"], true, "必须恢复拆分待办：{recovered}");
    assert!(split["reason"].is_null(), "{recovered}");
    assert_eq!(split["todo"], true, "{recovered}");
    assert!(recovered["files"]["src/big.rs"].is_object(), "{recovered}");

    let new_calls = &lab.agent_calls()[calls_before_corrupt..];
    assert!(
        new_calls.iter().all(|c| !c.contains(&"--text".to_string())),
        "重放恢复绝不能重发历史 --text：{new_calls:?}"
    );

    // 恢复提交后即便 state.json.bad 仍在，常规读取与加锁不得误触发再次重放。
    let locked_again = aigit_bigfile::state::lock(&repo).unwrap();
    assert!(
        !locked_again.quarantined,
        "有效 state.json 落盘后不得因残留 state.json.bad 误触发重放"
    );
    drop(locked_again);

    // 恢复后的拆分待办在文件缩回时仍能被正确清理。
    lab.publish(&a, "src/big.rs", &lines("x", 6));
    let split_calls = lab.tells(SPLIT_BIG);
    assert!(
        split_calls
            .last()
            .is_some_and(|c| c.contains(&"--clear".to_string())),
        "恢复后的拆分待办在文件缩回后应补发 --clear：{split_calls:?}"
    );
}

#[cfg(unix)]
fn install_blocking_clear_agent(lab: &Lab, state_path: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let enter = lab.root.join("clear.entered");
    let release = lab.root.join("clear.release");
    let probe = lab.root.join("clear-state.log");
    let blocker = format!(
        r#"#!/bin/sh
if [ -e '{state}' ]; then
    printf 'exists\n' >> '{probe}'
else
    printf 'absent\n' >> '{probe}'
fi
tmp='{enter}.tmp.$$'
printf 'entered\n' > "$tmp"
mv "$tmp" '{enter}'
i=0
while [ ! -f '{release}' ] && [ "$i" -lt 3000 ]; do
    sleep 0.01
    i=$((i + 1))
done
echo '{{"ok":true}}'
"#,
        state = state_path.display(),
        probe = probe.display(),
        enter = enter.display(),
        release = release.display(),
    );
    lab.write_exec(lab.bin_dir.join("aigit-agent"), &blocker);
    (enter, release, probe)
}

/// 在 `--clear` 期间被进程终止，验证：
/// 1) `--clear` 执行时尚未提交 `state.json`；
/// 2) 进程被强杀后不留半成品 `state.json`；
/// 3) 下一次真实 `on-event` 重新完整重放、幂等补做 `--clear` 并提交完整状态。
#[cfg(unix)]
#[test]
fn corrupt_state_interrupted_during_replay_clear_redoes_safely() {
    let lab = Lab::new("corrupt-interrupt-clear");
    lab.mock_agent();
    small_limits(&lab);

    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    lab.land(&a);
    assert_eq!(lab.tells(SPLIT_BIG).len(), 1);
    let expected_seq = read_state_json(&lab)["seq"].as_i64().unwrap();

    // 在工作目录把文件缩回上限以内（不新发布事件），使重放时的 live 核对需要补发一次 `--clear`。
    lab.write(&a, "src/big.rs", &lines("x", 6));
    let dir = lab.data_dir().join("bigfile");
    let state_path = dir.join("state.json");
    fs::write(&state_path, "{corrupt").unwrap();

    let (enter, release, probe) = install_blocking_clear_agent(&lab, &state_path);
    let mut cmd = lab.command(bigfile_bin(), &lab.repo().join(".git"));
    cmd.arg("on-event")
        .env("AIGIT_EXE", aigit_bin())
        .env("AIGIT_DIR", lab.data_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    aigit_test_kit::write_stdin(child.stdin.take().unwrap(), b"");
    let guard = KillGuard {
        child: Some(child),
        release,
    };

    aigit_test_kit::wait_for("重放进入 --clear 屏障", || enter.exists());
    assert_eq!(
        fs::read_to_string(&probe).unwrap().trim(),
        "absent",
        "重放执行幂等 --clear 之前不得提前提交 state.json"
    );
    assert!(!state_path.exists());
    assert!(dir.join("state.json.bad").exists());

    guard.kill_and_wait();
    assert!(!state_path.exists(), "中途退出后不应留下 state.json");
    assert!(dir.join("state.json.bad").exists());

    let calls_before_retry = lab.agent_calls().len();
    lab.mock_agent();
    lab.on_event(&[]);

    assert!(state_path.exists(), "重试运行必须提交完整恢复状态");
    let recovered = read_state_json(&lab);
    assert!(recovered["recovered"].is_i64(), "{recovered}");
    assert_eq!(recovered["seq"], expected_seq, "{recovered}");
    let retry_calls = &lab.agent_calls()[calls_before_retry..];
    assert!(
        retry_calls
            .iter()
            .all(|c| !c.contains(&"--text".to_string())),
        "重试重放不得重发历史 --text：{retry_calls:?}"
    );
    assert!(
        retry_calls
            .iter()
            .any(|c| c.iter().any(|x| x == SPLIT_BIG) && c.contains(&"--clear".to_string())),
        "重试重放必须幂等补做 --clear：{retry_calls:?}"
    );
}

/// 重放超过 50 条历史事件且后续分页失败时，重放路径不得每 50 条写入部分检查点，
/// 也不能在拉取历史失败后提交半成品 `state.json`。
#[cfg(unix)]
#[test]
fn replay_over_50_events_never_writes_partial_checkpoint() {
    let lab = Lab::new("replay-no-checkpoint");
    let dir = lab.data_dir().join("bigfile");
    fs::create_dir_all(&dir).unwrap();
    let state_path = dir.join("state.json");
    fs::write(&state_path, "{corrupt").unwrap();

    // 生成满页（1000 条）无副作用历史事件，使重放经过多个 50 条边界后再拉下一页并失败。
    let mut page1 = String::from(r#"{"ok":true,"events":["#);
    for seq in 1..=1000 {
        if seq > 1 {
            page1.push(',');
        }
        page1.push_str(&format!(
            r#"{{"seq":{seq},"time":1700000000,"kind":"conflict_cleared","change":"c1","data":{{}}}}"#
        ));
    }
    page1.push_str("]}");
    let page1_file = lab.root.join("page1.json");
    fs::write(&page1_file, &page1).unwrap();

    let probe_file = lab.root.join("page2-state.log");
    let fake_aigit = lab.root.join("fake-aigit");
    let script = format!(
        r#"#!/bin/sh
since=""
prev=""
for arg in "$@"; do
    if [ "$prev" = "--since" ]; then
        since="$arg"
        break
    fi
    prev="$arg"
done
if [ "$since" = "0" ]; then
    cat '{page1}'
    exit 0
fi
if [ -e '{state}' ]; then
    printf 'exists\n' > '{probe}'
else
    printf 'absent\n' > '{probe}'
fi
exit 1
"#,
        page1 = page1_file.display(),
        state = state_path.display(),
        probe = probe_file.display(),
    );
    lab.write_exec(&fake_aigit, &script);

    let mut cmd = lab.command(bigfile_bin(), &lab.repo().join(".git"));
    cmd.arg("on-event")
        .env("AIGIT_EXE", &fake_aigit)
        .env("AIGIT_DIR", lab.data_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    aigit_test_kit::write_stdin(child.stdin.take().unwrap(), b"");
    let out = aigit_test_kit::wait_child_output(
        "aigit-bigfile replay fail",
        child,
        aigit_test_kit::WAIT_LIMIT,
    );
    assert!(
        !out.status.success(),
        "历史事件分页拉取失败时必须报错退出，不得当作恢复完成"
    );
    assert_eq!(
        fs::read_to_string(&probe_file).unwrap().trim(),
        "absent",
        "重放 1000 条（跨越多个 50 条边界）后发起下一页拉取前，不得写入任何部分检查点 state.json"
    );
    assert!(
        !Path::new(&state_path).exists(),
        "重放失败后绝不能留下半成品 state.json"
    );
    assert!(dir.join("state.json.bad").exists());
}
