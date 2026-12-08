//! Ask the plugins registered at the point `status` (`aigit.status`) how
//! they stand, in parallel, for `aigit status`.
//!
//! The point is found and run like the other two (`hook.rs`): the file
//! `hooks/status`, then each name in `aigit.status`, as `aigit-<name> status
//! --json`, at most `aigit.pluginStatusTimeout` each (default 2s). A
//! program not found, that cannot start, runs too long, fails, or says no
//! JSON object, is said with `ok: false` and why, never skipped.
use crate::plugin;
use aigit_core::error::Result;
use aigit_core::{Store, git, hook, queue};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const POINT: &str = "status";
pub const KEY: &str = "aigit.status";
/// Set in child plugin environments so a plugin calling `aigit status` from
/// inside its own `status --json` never recurses.
pub const IN_PLUGIN_STATUS: &str = "AIGIT_IN_PLUGIN_STATUS";
pub const TIMEOUT_KEY: &str = "aigit.pluginStatusTimeout";
pub const DEFAULT_TIMEOUT_SECS: u64 = 2;

pub fn in_plugin_status() -> bool {
    std::env::var_os(IN_PLUGIN_STATUS).is_some()
}

/// The programs to ask: those at the point `status`.
fn programs(store: &Store) -> Result<Vec<hook::Program>> {
    let found = hook::programs(store, POINT, KEY)?;
    if !found.is_empty() {
        return Ok(found);
    }
    legacy(store)
}

/// Transitional: before the point `status`, every plugin registered at
/// `aigit.preLand` or `aigit.onEvent` was asked. Where nothing at all is
/// registered at `status` (no plugin has been installed again since), they
/// still are. Remove once every aigit-plus plugin's `install` registers at
/// `status` (it does from 2026-12-08) and the repositories in use have run
/// `install` again: after 2027-03-01.
fn legacy(store: &Store) -> Result<Vec<hook::Program>> {
    let mut names: Vec<String> = Vec::new();
    for key in [queue::KEY, plugin::KEY] {
        for name in store.git.config_all(key)? {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    let locate = |name: String| {
        let path = if hook::plain(&name) {
            hook::locate(&store.git, &name)
        } else {
            let shown = name.escape_debug();
            Err(format!(
                "插件名 {shown} 不能用：只能是字母、数字和 - _ .，以字母或数字开头"
            ))
        };
        hook::Program { name, path }
    };
    Ok(names.into_iter().map(locate).collect())
}

/// Ask every program at the point `status` how it stands, all at once.
pub fn collect(store: &Store, cwd: &Path) -> Result<Value> {
    let programs = programs(store)?;
    if programs.is_empty() {
        return Ok(json!([]));
    }
    let limit = store.config_secs(TIMEOUT_KEY, DEFAULT_TIMEOUT_SECS);
    let data_dir = &store.dir;
    let pid = std::process::id();
    store.git.rest();

    if programs.len() == 1 {
        let one = query_one(&programs[0], 0, cwd, data_dir, limit, pid);
        return Ok(Value::Array(vec![one]));
    }

    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = programs
            .iter()
            .enumerate()
            .map(|(idx, program)| {
                scope.spawn(move || query_one(program, idx, cwd, data_dir, limit, pid))
            })
            .collect();
        handles
            .into_iter()
            .zip(programs.iter())
            .map(|(handle, program)| {
                handle.join().unwrap_or_else(|_| {
                    fail_entry(&program.name, "查询插件状态时内部线程异常退出".into())
                })
            })
            .collect()
    });
    Ok(Value::Array(results))
}

fn query_one(
    program: &hook::Program,
    idx: usize,
    cwd: &Path,
    data_dir: &Path,
    limit: Duration,
    pid: u32,
) -> Value {
    let name = program.name.as_str();
    let mut cmd = match program.command(POINT) {
        Ok(cmd) => cmd,
        Err(why) => return fail_entry(name, why),
    };
    if !name.is_empty() {
        cmd.arg("--json");
    }
    cmd.current_dir(cwd)
        .env("AIGIT_DIR", data_dir)
        .env(IN_PLUGIN_STATUS, "1")
        .env_remove(queue::IN_HOOK)
        .env_remove(git::NESTED);
    for key in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(key);
    }
    let part = if name.is_empty() { "hook" } else { name };
    let scratch: PathBuf = data_dir.join(format!("status-{pid}-{idx}-{part}"));
    match hook::run(cmd, &scratch, "", limit, &|| Ok(false)) {
        Err(e) => fail_entry(name, e.message),
        Ok(hook::Ran::NoStart(e)) => fail_entry(name, format!("无法启动：{e}")),
        Ok(hook::Ran::Timeout) => {
            fail_entry(name, format!("超过 {} 秒没有结束，已终止", limit.as_secs()))
        }
        Ok(hook::Ran::Flood) => fail_entry(
            name,
            format!("输出超过 {} MB，已终止", hook::OUTPUT_MAX >> 20),
        ),
        Ok(hook::Ran::Stopped) => fail_entry(name, "被停下了".to_string()),
        Ok(hook::Ran::Exited {
            status,
            stdout,
            stderr,
        }) => parse_output(name, status, &stdout, &stderr),
    }
}

fn parse_output(name: &str, status: std::process::ExitStatus, stdout: &str, stderr: &str) -> Value {
    let trimmed = stdout.trim();
    let parsed = serde_json::from_str::<Value>(trimmed);
    if !status.success() {
        let why = parsed
            .ok()
            .and_then(|v| {
                v["message"]
                    .as_str()
                    .filter(|m| !m.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| {
                let said = format!("{}\n{}", stderr.trim(), trimmed);
                let said = hook::tail(said.trim(), 200);
                if said.is_empty() {
                    format!("没有成功（{status}）")
                } else {
                    said
                }
            });
        return fail_entry(name, why);
    }
    let val = match parsed {
        Ok(v) if v.is_object() => v,
        Ok(_) => return fail_entry(name, "输出不是 JSON 对象".to_string()),
        Err(_) if trimmed.is_empty() => {
            return fail_entry(name, "输出不是合法的 JSON（标准输出为空）".to_string());
        }
        Err(e) => return fail_entry(name, format!("输出不是合法的 JSON：{e}")),
    };
    if val["ok"] == Value::Bool(false) {
        let why = val["message"]
            .as_str()
            .filter(|m| !m.is_empty())
            .unwrap_or("插件返回 ok: false")
            .to_string();
        return fail_entry(name, why);
    }
    let alarms = match val.get("alarms") {
        None => vec![],
        Some(v) => match v.as_array() {
            Some(arr) => arr.clone(),
            None => return fail_entry(name, "返回的 alarms 不是数组".to_string()),
        },
    };
    let held = match val.get("held") {
        None => vec![],
        Some(v) => match v.as_array() {
            Some(arr) => arr.clone(),
            None => return fail_entry(name, "返回的 held 不是数组".to_string()),
        },
    };
    json!({
        "name": name,
        "ok": true,
        "error": Value::Null,
        "alarm_count": alarms.len(),
        "alarms": alarms,
        "held_count": held.len(),
        "held": held,
    })
}

fn fail_entry(name: &str, error: String) -> Value {
    json!({
        "name": name,
        "ok": false,
        "error": error,
        "alarm_count": 0,
        "alarms": [],
        "held_count": 0,
        "held": [],
    })
}
