//! Query registered plugins' `status --json` in parallel for `aigit status`.
//!
//! Each plugin in `aigit.preLand` and `aigit.onEvent` is queried at most once,
//! with a per-plugin timeout (`aigit.pluginStatusTimeout`, default 2s). Any
//! missing program, launch failure, timeout, non-zero exit, or non-JSON output
//! is reported as `ok: false` with a reason rather than silently skipped.
use crate::plugin;
use aigit_core::error::Result;
use aigit_core::{Store, git, hook, platform, queue};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// Set in child plugin environments so a plugin calling `aigit status` from
/// inside its own `status --json` never recurses.
pub const IN_PLUGIN_STATUS: &str = "AIGIT_IN_PLUGIN_STATUS";
pub const TIMEOUT_KEY: &str = "aigit.pluginStatusTimeout";
pub const DEFAULT_TIMEOUT_SECS: u64 = 2;

pub fn in_plugin_status() -> bool {
    std::env::var_os(IN_PLUGIN_STATUS).is_some()
}

/// Unique plugin names registered under `aigit.preLand` or `aigit.onEvent`,
/// preserving configuration order. Files in `hooks/` are excluded because they
/// are not `aigit-<name>` plugins and do not take subcommands.
fn registered_names(store: &Store) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for key in [queue::KEY, plugin::KEY] {
        for name in store.git.config_all(key)? {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    Ok(names)
}

/// Run `aigit-<name> status --json` concurrently for every registered plugin.
pub fn collect(store: &Store, cwd: &Path) -> Result<Value> {
    let names = registered_names(store)?;
    if names.is_empty() {
        return Ok(json!([]));
    }
    let limit = store.config_secs(TIMEOUT_KEY, DEFAULT_TIMEOUT_SECS);
    let exe = std::env::current_exe().ok();
    let data_dir = &store.dir;
    let pid = std::process::id();
    store.git.rest();

    if names.len() == 1 {
        let one = query_one(&names[0], 0, cwd, data_dir, exe.as_deref(), limit, pid);
        return Ok(Value::Array(vec![one]));
    }

    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(idx, name)| {
                let exe = exe.as_deref();
                scope.spawn(move || query_one(name, idx, cwd, data_dir, exe, limit, pid))
            })
            .collect();
        handles
            .into_iter()
            .zip(names.iter())
            .map(|(handle, name)| {
                handle
                    .join()
                    .unwrap_or_else(|_| fail_entry(name, "查询插件状态时内部线程异常退出".into()))
            })
            .collect()
    });
    Ok(Value::Array(results))
}

fn query_one(
    name: &str,
    idx: usize,
    cwd: &Path,
    data_dir: &Path,
    exe: Option<&Path>,
    limit: Duration,
    pid: u32,
) -> Value {
    if !hook::plain(name) {
        let shown = name.escape_debug();
        return fail_entry(
            name,
            format!("插件名 {shown} 不能用：只能是字母、数字和 - _ .，以字母或数字开头"),
        );
    }
    let program = format!("aigit-{name}");
    let Some(path) = platform::find_program(&program) else {
        return fail_entry(name, format!("没有找到程序 {program}"));
    };
    let mut cmd = platform::hook_command(&path);
    cmd.args(["status", "--json"])
        .current_dir(cwd)
        .env("AIGIT_DIR", data_dir)
        .env(IN_PLUGIN_STATUS, "1")
        .env_remove(queue::IN_HOOK)
        .env_remove(git::NESTED);
    if let Some(exe) = exe {
        cmd.env("AIGIT_EXE", exe);
    }
    for key in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(key);
    }
    let scratch = data_dir.join(format!("status-{pid}-{idx}-{name}"));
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

fn parse_output(
    name: &str,
    status: std::process::ExitStatus,
    stdout: &str,
    stderr: &str,
) -> Value {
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
