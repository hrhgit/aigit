//! Shared assertions and test utilities across `aigit-agent` integration tests.

use super::{Scene, WAIT_LIMIT, wait_center_idle, wait_for_ok, wake::tell_cmd};
use aigit_plugin_kit::fsutil::try_lock_exclusive_checked;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Whether the kernel currently holds any active hold on `dir`.
pub fn kernel_holds(scene: &Scene, dir: &str) -> bool {
    scene.aigit(&scene.dir(dir), &["hold", "--list"])["held"] == true
}

/// The model has stopped while background work may still run: idle, but unconfirmed.
pub fn assert_idle_unconfirmed(scene: &Scene, dir: &str) {
    let st = scene.agent_status(dir);
    assert!(st["idle"].is_u64(), "the model has stopped: {st}");
    assert_eq!(st["idle_confirmed"], false, "{st}");
}

/// Active hold keys recorded by the kernel for `dir`.
pub fn hold_keys(scene: &Scene, dir: &str) -> Vec<String> {
    scene.aigit(&scene.dir(dir), &["hold", "--list"])["holds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h["key"].as_str().map(str::to_string))
        .collect()
}

/// Undelivered notes (`held` JSON array) reported by `aigit agent status` for `dir`.
pub fn undelivered(scene: &Scene, dir: &str) -> Vec<Value> {
    undelivered_from(&scene.agent_status(dir))
}

/// Extract undelivered notes (`held` JSON array) from an `agent_status` JSON value.
pub fn undelivered_from(status: &Value) -> Vec<Value> {
    status["held"].as_array().cloned().unwrap_or_default()
}

/// Alarm `kind` strings reported by `aigit agent status` for `dir`.
pub fn alarm_kinds(scene: &Scene, dir: &str) -> Vec<String> {
    alarm_kinds_from(&scene.agent_status(dir))
}

/// Extract alarm `kind` strings from an `agent_status` JSON value.
pub fn alarm_kinds_from(status: &Value) -> Vec<String> {
    status["alarms"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["kind"].as_str().map(str::to_string))
        .collect()
}

/// Read `<gitdir>/aigit-work.json` without taking `aigit-work.lock`, so polling
/// never causes background `spread` to observe `CommandBusy` and skip `dir`.
fn work_state_readonly(scene: &Scene, dir_path: &Path) -> Value {
    let git_dir = scene.git(dir_path, &["rev-parse", "--git-dir"]);
    let git_dir_path = if Path::new(&git_dir).is_absolute() {
        PathBuf::from(git_dir)
    } else {
        dir_path.join(git_dir)
    };
    fs::read(git_dir_path.join("aigit-work.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}

fn is_ancestor(scene: &Scene, dir_path: &Path, anc: &str, desc: &str) -> bool {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir_path)
        .args(["merge-base", "--is-ancestor", anc, desc]);
    scene.env(&mut cmd);
    cmd.status().is_ok_and(|s| s.success())
}

/// Wait until any open landing settles and `dir` has caught up to current `refs/aigit/main`
/// without holding `aigit-work.lock` while background `spread` is running.
pub fn wait_dir_caught_up(scene: &Scene, dir: &str) {
    wait_caught_up_inner(scene, dir, None);
}

/// Wait until any open landing settles, `dir` has caught up to current `refs/aigit/main`,
/// and `file` equals `expected` without holding `aigit-work.lock` during `spread`.
pub fn wait_caught_up(scene: &Scene, dir: &str, file: &str, expected: &str) {
    wait_caught_up_inner(scene, dir, Some((file, expected)));
}

fn wait_caught_up_inner(scene: &Scene, dir: &str, file_check: Option<(&str, &str)>) {
    scene.settle();
    wait_center_idle(&scene.data(), &[], WAIT_LIMIT);
    let dir_path = scene.dir(dir);
    let main = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    wait_for_ok("main caught up into workdir", || {
        let content_ok = match file_check {
            Some((file, expected)) => {
                fs::read_to_string(dir_path.join(file)).ok().as_deref() == Some(expected)
            }
            None => true,
        };
        let head = scene.git(&dir_path, &["rev-parse", "HEAD"]);
        let ws = work_state_readonly(scene, &dir_path);
        let reached = head == main || is_ancestor(scene, &dir_path, &main, &head);
        // 状态文件只存跟主干的步子（`caught_up_from` 由 status 从步子算出来，不落盘）。
        let caught = ws["caught_up_steps"]
            .as_array()
            .is_some_and(|steps| !steps.is_empty());
        if content_ok && caught && ws["merging"].is_null() && reached {
            Ok(())
        } else {
            let content = file_check.map(|(f, _)| fs::read_to_string(dir_path.join(f)).ok());
            Err(format!(
                "dir={dir} want_main={main} head={head} content={content:?} work={ws}"
            ))
        }
    });
    wait_for_ok("workdir status reflects caught-up main", || {
        let st = scene.aigit(&dir_path, &["status", "--no-plugins"]);
        if st["caught_up_from"].is_string()
            && st["base"].as_str() == Some(main.as_str())
            && st["merging"].is_null()
        {
            Ok(())
        } else {
            Err(format!("dir={dir} want_main={main} status={st}"))
        }
    });
}

/// Run `aigit -C <dir> agent tell <args...>` and assert success.
pub fn tell(scene: &Scene, dir: &str, args: &[&str]) -> Value {
    let (code, val) = tell_cmd(scene, dir, args);
    assert_eq!(code, 0, "tell {args:?} failed: {val}");
    assert_eq!(val["ok"], true, "tell {args:?}: {val}");
    val
}

/// Commit subject of `refs/aigit/main`.
pub fn main_subject(scene: &Scene) -> String {
    scene.git(
        &scene.repo,
        &["log", "-1", "--format=%s", "refs/aigit/main"],
    )
}

/// Wait until `dir`'s persisted `session.hook_seq` advances strictly past `seq_before`.
pub fn wait_hook_seq_after(scene: &Scene, dir: &str, seq_before: u64) {
    wait_for_ok("hook_seq advances", || {
        let state_path = scene.state_file(dir);
        let bytes =
            fs::read(&state_path).map_err(|e| format!("read {}: {e}", state_path.display()))?;
        let val = serde_json::from_slice::<Value>(&bytes)
            .map_err(|e| format!("parse {}: {e}", state_path.display()))?;
        let seq = val["session"]["hook_seq"].as_u64().unwrap_or(0);
        if seq > seq_before {
            Ok(())
        } else {
            Err(format!("dir={dir} hook_seq={seq} <= {seq_before}"))
        }
    });
}

/// Wait until a turn-end hook has released the directory lock after writing
/// the state that the test is about to confirm.
pub fn wait_state_lock_free(scene: &Scene, dir: &str) {
    let lock_path = scene.state_file(dir).with_extension("lock");
    wait_for_ok("回合结束释放目录锁", || {
        let lock = try_lock_exclusive_checked(&lock_path).map_err(|e| e.to_string())?;
        if let Some(lock) = lock {
            drop(lock);
            Ok(())
        } else {
            Err(format!("仍在占用 {}", lock_path.display()))
        }
    });
}

/// Parse all `git` subcommands recorded under a `GIT_TRACE2_EVENT` directory.
pub fn collect_git_trace(trace_dir: &Path) -> Vec<String> {
    trace_commands(trace_dir, false)
}

fn trace_commands(trace_dir: &Path, distinguish_registry: bool) -> Vec<String> {
    let mut gits = Vec::new();
    let Ok(entries) = fs::read_dir(trace_dir) else {
        return gits;
    };
    for entry in entries.flatten() {
        let Ok(text) = fs::read_to_string(entry.path()) else {
            continue;
        };
        for line in text.lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if event["event"] != "start" {
                continue;
            }
            let Some(argv) = event["argv"].as_array() else {
                continue;
            };
            let mut words = argv.iter().skip(1).filter_map(Value::as_str);
            while let Some(word) = words.next() {
                if word == "-C" || word == "-c" {
                    words.next();
                } else if !word.starts_with('-') {
                    if distinguish_registry
                        && word == "config"
                        && words.eq([
                            "--local",
                            "--null",
                            "--get-regexp",
                            r"^aigit-agent\.host\..*\.path$",
                        ])
                    {
                        gits.push("host-registry".into());
                    } else {
                        gits.push(word.to_string());
                    }
                    break;
                }
            }
        }
    }
    gits
}

/// Run a Claude hook under `GIT_TRACE2_EVENT` and return `(git_subcommands, stderr)`.
pub fn hook_git_trace(
    scene: &Scene,
    trace_name: &str,
    hook_name: &str,
    payload: &Value,
) -> (Vec<String>, String) {
    let trace = scene.root.join(trace_name);
    let _ = fs::remove_dir_all(&trace);
    fs::create_dir_all(&trace).unwrap();
    let mut cmd = Command::new(crate::common::claude_bin());
    cmd.args(["hook", hook_name])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("GIT_TRACE2_EVENT", &trace);
    let mut child = cmd.spawn().unwrap();
    let may_close_early = matches!(
        hook_name,
        "PreToolUse" | "before-tool" | "tools/pre-execute"
    );
    super::write_stdin(&mut child, payload.to_string().as_bytes(), may_close_early);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let commands = trace_commands(&trace, true);
    (commands, String::from_utf8_lossy(&out.stderr).into_owned())
}

/// RAII temporary directory guard for standalone host e2e tests.
pub struct TempDirGuard(pub PathBuf);

impl TempDirGuard {
    pub fn new(prefix: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
