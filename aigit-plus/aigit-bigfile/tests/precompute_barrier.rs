//! `version` 事件锁外预计算回归：
//! - `git diff-tree` 预计算停在屏障处时，另一进程不等待 `state.lock` 即可处理并落盘更大的 `closed` 事件；
//! - 放行旧 `version` 后按最新游标跳过，游标不回退、关闭记录不复活、不更新热度、不发送僵尸 notice；
//! - 同批次相同 `(base, version)` 只执行一次 `git diff-tree`。
//!
//! 平台说明：依赖 POSIX `sh` 包装 `git` 拦截 `diff-tree`，按 `#[cfg(unix)]` 编入。
#![cfg(unix)]

mod common;
use common::{BIGFILE, Lab, aigit_bin, lines};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Stdio};

const NOTICE_BIG: &str = "aigit-bigfile:notice:src/big.rs";

fn small_limits(lab: &Lab) {
    lab.config("aigit-bigfile.warnLines", "5");
    lab.config("aigit-bigfile.maxLines", "10");
    lab.config("aigit-bigfile.docWarnLines", "3");
    lab.config("aigit-bigfile.docMaxLines", "6");
}

fn read_state_json(lab: &Lab) -> Value {
    let raw = fs::read_to_string(lab.data_dir().join("bigfile/state.json")).unwrap();
    serde_json::from_str(&raw).unwrap()
}

struct BarrierChild {
    child: Option<Child>,
    release: PathBuf,
}

impl BarrierChild {
    fn is_running(&mut self) -> bool {
        self.child.as_mut().unwrap().try_wait().unwrap().is_none()
    }

    fn wait_ok(mut self) -> std::process::Output {
        let child = self.child.take().unwrap();
        let out = aigit_plugin_kit::testing::wait_child_output(
            "aigit-bigfile on-event",
            child,
            aigit_plugin_kit::testing::WAIT_LIMIT,
        );
        assert!(
            out.status.success(),
            "on-event failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }
}

impl Drop for BarrierChild {
    fn drop(&mut self) {
        let _ = fs::write(&self.release, "release\n");
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// 在独立目录安装 POSIX `git` 包装脚本：记录每次 `diff-tree` 调用；
/// 仅当环境提供 `BIGFILE_BARRIER_ENTER` / `BIGFILE_BARRIER_RELEASE` 时在 `diff-tree` 处停住。
fn install_git_wrapper(lab: &Lab) -> (PathBuf, PathBuf) {
    let real_git = aigit_plugin_kit::platform::on_path("git").expect("PATH 上应有 git");
    let wrap_dir = lab.root.join("wrap-git-bin");
    let log_path = lab.root.join("diff-tree.log");
    let script = format!(
        r#"#!/bin/sh
real_git='{real_git}'
log_file='{log_file}'
is_diff=0
for arg in "$@"; do
    if [ "$arg" = "diff-tree" ]; then
        is_diff=1
        break
    fi
done
if [ "$is_diff" -eq 1 ]; then
    printf 'diff-tree\n' >> "$log_file"
    if [ -n "${{BIGFILE_BARRIER_ENTER:-}}" ] && [ -n "${{BIGFILE_BARRIER_RELEASE:-}}" ]; then
        tmp="${{BIGFILE_BARRIER_ENTER}}.tmp.$$"
        printf 'entered\n' > "$tmp"
        mv "$tmp" "$BIGFILE_BARRIER_ENTER"
        i=0
        while [ ! -f "$BIGFILE_BARRIER_RELEASE" ] && [ "$i" -lt 3000 ]; do
            sleep 0.01
            i=$((i + 1))
        done
    fi
fi
exec "$real_git" "$@"
"#,
        real_git = real_git.display(),
        log_file = log_path.display()
    );
    lab.write_exec(wrap_dir.join("git"), &script);
    (wrap_dir, log_path)
}

fn spawn_on_event(
    lab: &Lab,
    events: &[Value],
    extra_bins: &[PathBuf],
    envs: &[(&str, &str)],
) -> Child {
    let input: String = events.iter().map(|e| format!("{e}\n")).collect();
    let mut bins: Vec<PathBuf> = extra_bins.to_vec();
    bins.push(lab.bin_dir.clone());
    let mut cmd = lab.command(BIGFILE, &lab.repo().join(".git"));
    cmd.arg("on-event")
        .env("PATH", aigit_plugin_kit::testing::test_path(bins))
        .env("AIGIT_EXE", aigit_bin())
        .env("AIGIT_DIR", lab.data_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    aigit_plugin_kit::testing::write_stdin(child.stdin.take().unwrap(), input.as_bytes());
    child
}

fn publish_big_unregistered(lab: &Lab, dir: &std::path::Path) -> (String, String, String) {
    let un = lab.bigfile(&["uninstall", "--json"]);
    assert_eq!(un.code, 0, "{} {}", un.out, un.err);
    lab.write(dir, "src/big.rs", &lines("x", 12));
    lab.aigit_env(dir, &["--json", "publish"], &[("AIGIT_NO_RUNNER", "1")]);
    let st_a = lab.aigit(dir, &["--json", "status"]);
    let change = st_a["status"]["change"]["id"].as_str().unwrap().to_string();
    let show = lab.aigit(&lab.repo(), &["--json", "show", &change]);
    let ver = show["version"]["commit"].as_str().unwrap().to_string();
    let base = show["version"]["base"].as_str().unwrap().to_string();
    (change, ver, base)
}

#[test]
fn version_precompute_does_not_block_closed_and_stale_event_is_skipped() {
    let lab = Lab::new("precompute-barrier");
    lab.mock_agent();
    small_limits(&lab);

    let a = lab.connect("a");
    // 先落一版小文件，使 state.json 已有有效游标与在途改动记录。
    lab.publish(&a, "src/init.rs", "fn init() {}\n");
    let st0 = read_state_json(&lab);
    let base_seq = st0["seq"].as_i64().unwrap();

    // 停掉自动 on-event 投递，避免后台 `plugin run` 抢先投递本测试要手工编排的 version 事件。
    let (change, ver, base) = publish_big_unregistered(&lab, &a);
    assert!(st0["changes"].get(&change).is_some(), "{st0}");
    assert_eq!(read_state_json(&lab)["seq"], base_seq);
    assert!(read_state_json(&lab)["files"].get("src/big.rs").is_none());
    assert!(lab.tells(NOTICE_BIG).is_empty());

    let (wrap_dir, diff_log) = install_git_wrapper(&lab);
    let enter = lab.root.join("barrier.entered");
    let release = lab.root.join("barrier.release");
    let old_seq = base_seq + 10;
    let new_seq = base_seq + 20;

    let ev_a = json!({
        "seq": old_seq,
        "time": 1_700_000_010,
        "kind": "version",
        "change": change,
        "data": {"version": ver, "base": base}
    });
    let ev_b = json!({
        "seq": new_seq,
        "time": 1_700_000_020,
        "kind": "closed",
        "change": change,
        "data": {}
    });

    // 启动进程 A，停在锁外 `git diff-tree` 预计算处。
    let child_a = spawn_on_event(
        &lab,
        &[ev_a],
        std::slice::from_ref(&wrap_dir),
        &[
            ("BIGFILE_BARRIER_ENTER", enter.to_str().unwrap()),
            ("BIGFILE_BARRIER_RELEASE", release.to_str().unwrap()),
        ],
    );
    let mut guard_a = BarrierChild {
        child: Some(child_a),
        release: release.clone(),
    };

    aigit_plugin_kit::testing::wait_for("A 进入 git diff-tree 屏障", || enter.exists());
    assert!(guard_a.is_running(), "A 应仍停在 git diff-tree 预计算处");

    // A 停在 diff-tree 时，B 必须不等待 state.lock 直接处理并落盘更大的 closed 事件。
    lab.on_event(&[ev_b]);
    let after_b = read_state_json(&lab);
    assert_eq!(
        after_b["seq"], new_seq,
        "B 应已把游标落盘到更大序号：{after_b}"
    );
    assert!(
        after_b["changes"].get(&change).is_none(),
        "B 处理 closed 后应移除改动记录：{after_b}"
    );
    assert!(
        guard_a.is_running(),
        "B 完成时 A 仍应被屏障挡住，证明 B 没有等 A 的锁"
    );

    // 放行 A：A 拿锁后识别 old_seq <= new_seq 并完全跳过。
    fs::write(&release, "go\n").unwrap();
    guard_a.wait_ok();

    let after_a = read_state_json(&lab);
    assert_eq!(
        after_a["seq"], new_seq,
        "放行旧 version 后游标必须保持在较大序号：{after_a}"
    );
    assert!(
        after_a["changes"].get(&change).is_none(),
        "过期 version 不得让已关闭记录复活：{after_a}"
    );
    assert!(
        after_a["files"].get("src/big.rs").is_none(),
        "过期 version 不得更新热度计数：{after_a}"
    );
    assert!(
        lab.tells(NOTICE_BIG).is_empty(),
        "过期 version 不得发送僵尸 notice：{:?}",
        lab.tells(NOTICE_BIG)
    );
    let diff_raw = fs::read_to_string(&diff_log).unwrap_or_default();
    let diffs: Vec<&str> = diff_raw.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(diffs.len(), 1, "A 应只预计算一次 diff-tree：{diffs:?}");
}

#[test]
fn duplicate_base_version_in_one_batch_diffs_once() {
    let lab = Lab::new("precompute-dedup");
    lab.mock_agent();
    small_limits(&lab);

    let a = lab.connect("a");
    let (change, ver, base) = publish_big_unregistered(&lab, &a);

    let (wrap_dir, diff_log) = install_git_wrapper(&lab);
    let batch = [
        json!({
            "seq": 900_101,
            "time": 1_700_000_101,
            "kind": "version",
            "change": change,
            "data": {"version": ver, "base": base}
        }),
        json!({
            "seq": 900_102,
            "time": 1_700_000_102,
            "kind": "version",
            "change": change,
            "data": {"version": ver, "base": base}
        }),
    ];
    let child = spawn_on_event(&lab, &batch, std::slice::from_ref(&wrap_dir), &[]);
    let out = aigit_plugin_kit::testing::wait_child_output(
        "aigit-bigfile on-event dedup",
        child,
        aigit_plugin_kit::testing::WAIT_LIMIT,
    );
    assert!(
        out.status.success(),
        "on-event failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let diff_count = fs::read_to_string(&diff_log)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .count();
    assert_eq!(
        diff_count, 1,
        "批内相同 (base, version) 只应执行一次 diff-tree"
    );
    let st = read_state_json(&lab);
    assert_eq!(st["seq"], 900_102, "{st}");
    assert_eq!(
        lab.tells(NOTICE_BIG).len(),
        1,
        "{:?}",
        lab.tells(NOTICE_BIG)
    );
}
