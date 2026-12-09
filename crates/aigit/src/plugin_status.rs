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
use aigit_core::{Store, hook, queue};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const POINT: &str = "status";
pub const KEY: &str = "aigit.status";
/// Set in child plugin environments so a plugin calling `aigit status` from
/// inside its own `status --json` never recurses.
pub use hook::IN_PLUGIN_STATUS;
pub const TIMEOUT_KEY: &str = "aigit.pluginStatusTimeout";
pub const DEFAULT_TIMEOUT_SECS: u64 = 2;

/// Path where plugin `name` may atomically publish its status JSON so
/// `aigit status` can read it without spawning a process:
/// `<git-common-dir>/aigit/<name>/status.json` (matching every plugin's
/// existing `<data_dir>/<name>/` layout).
pub fn status_file(data_dir: &Path, name: &str) -> PathBuf {
    data_dir.join(name).join("status.json")
}

pub fn in_plugin_status() -> bool {
    std::env::var_os(IN_PLUGIN_STATUS).is_some()
}

/// Ignored entries in `aigit.pluginPath` (relative paths or missing directories),
/// reported once by `aigit status` without failing the command.
pub fn path_warnings(store: &Store) -> Value {
    let warnings: Vec<Value> = hook::plugin_paths(&store.git)
        .warnings
        .into_iter()
        .map(|w| {
            json!({
                "path": w.path,
                "reason": w.reason.as_str(),
                "message": w.message,
            })
        })
        .collect();
    Value::Array(warnings)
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
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (point, key) in [(queue::POINT, queue::KEY), (plugin::POINT, plugin::KEY)] {
        for program in hook::programs(store, point, key)? {
            if !program.name.is_empty() && seen.insert(program.name.clone()) {
                out.push(program);
            }
        }
    }
    Ok(out)
}

fn has_status_file(data_dir: &Path, program: &hook::Program) -> bool {
    !program.name.is_empty()
        && hook::plain(&program.name)
        && status_file(data_dir, &program.name).exists()
}

/// Ask every program at the point `status` how it stands, all at once.
pub fn collect(store: &Store, cwd: &Path) -> Result<Value> {
    let programs = programs(store)?;
    if programs.is_empty() {
        return Ok(json!([]));
    }
    let limit = store.config_secs(TIMEOUT_KEY, DEFAULT_TIMEOUT_SECS);
    let pid = std::process::id();
    let needs_spawn = programs.iter().any(|p| !has_status_file(&store.dir, p));
    if needs_spawn {
        store.git.rest();
        // What an `aigit status` killed while it asked left behind: none runs
        // anywhere near this long.
        hook::sweep(
            &store.dir,
            "status-",
            Duration::from_secs(3600).max(limit * 2),
        );
    }

    let at = &hook::Places::of(store);
    if programs.len() == 1 {
        let one = query_one(&programs[0], 0, cwd, at, limit, pid);
        return Ok(Value::Array(vec![one]));
    }

    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = programs
            .iter()
            .enumerate()
            .map(|(idx, program)| scope.spawn(move || query_one(program, idx, cwd, at, limit, pid)))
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
    at: &hook::Places,
    limit: Duration,
    pid: u32,
) -> Value {
    let name = program.name.as_str();
    if !name.is_empty() && hook::plain(name) {
        let path = status_file(&at.data_dir, name);
        match fs::read_to_string(&path) {
            Ok(text) => return parse_json(name, &text),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return fail_entry(name, format!("读不出 {}：{e}", path.display())),
        }
    }
    let mut cmd = match program.command(POINT, hook::Called::Status, at) {
        Ok(cmd) => cmd,
        Err(why) => return fail_entry(name, why.message),
    };
    if !name.is_empty() {
        cmd.arg("--json");
    }
    cmd.current_dir(cwd);
    let part = if name.is_empty() { "hook" } else { name };
    let scratch = match hook::scratch(&at.data_dir, &format!("status-{pid}-{idx}-{part}")) {
        Ok(scratch) => scratch,
        Err(e) => return fail_entry(name, e.message),
    };
    match hook::run(cmd, &scratch, "", limit, &|| Ok(false)) {
        Err(e) => fail_entry(name, e.message),
        Ok(hook::Ran::Exited {
            status,
            stdout,
            stderr,
        }) => parse_output(name, status, &stdout, &stderr),
        Ok(other) => fail_entry(name, other.failure(limit, 200).unwrap_or_default()),
    }
}

fn parse_output(name: &str, status: std::process::ExitStatus, stdout: &str, stderr: &str) -> Value {
    let trimmed = stdout.trim();
    if !status.success() {
        let why = serde_json::from_str::<Value>(trimmed)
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
    parse_json(name, trimmed)
}

fn parse_json(name: &str, raw: &str) -> Value {
    let trimmed = raw.trim();
    let val = match serde_json::from_str::<Value>(trimmed) {
        Ok(v) if v.is_object() => v,
        Ok(_) => return fail_entry(name, "输出不是 JSON 对象".to_string()),
        Err(_) if trimmed.is_empty() => {
            return fail_entry(name, "输出不是合法的 JSON（内容为空）".to_string());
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
    let opt_array = |field: &str| match val.get(field) {
        None => Ok(vec![]),
        Some(v) => v
            .as_array()
            .cloned()
            .ok_or_else(|| format!("返回的 {field} 不是数组")),
    };
    let (alarms, held) = match (opt_array("alarms"), opt_array("held")) {
        (Ok(a), Ok(h)) => (a, h),
        (Err(why), _) | (_, Err(why)) => return fail_entry(name, why),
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
