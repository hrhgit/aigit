//! Ask the plugins registered at the point `status` (`aigit.status`) how
//! they stand, in parallel, for `aigit status`.
//!
//! The point is found and run like the other two (`hook.rs`): the file
//! `hooks/status`, then each name in `aigit.status`, as `aigit-<name> status
//! --json`, at most `aigit.pluginStatusTimeout` each (default 10s). A
//! program not found, that cannot start, runs too long, fails, or says no
//! JSON object, is said with `ok: false` and why, never skipped.
use crate::center::Center;
use crate::plugin::exec;
use aigit_core::error::Result;
use aigit_core::platform::LockContext;
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const POINT: &str = "status";
pub const KEY: &str = "aigit.status";
/// Set in child plugin environments so a plugin calling `aigit status` from
/// inside its own `status --json` never recurses.
pub use exec::IN_PLUGIN_STATUS;
pub const TIMEOUT_KEY: &str = "aigit.pluginStatusTimeout";
pub const DEFAULT_TIMEOUT_SECS: u64 = 10;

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
pub fn path_warnings(center: &Center) -> Value {
    let warnings: Vec<Value> = exec::plugin_paths(&center.git)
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
fn programs(center: &Center) -> Result<Vec<exec::Program>> {
    exec::programs(center, POINT, KEY)
}

fn has_status_file(data_dir: &Path, program: &exec::Program) -> bool {
    !program.name.is_empty()
        && exec::plain(&program.name)
        && status_file(data_dir, &program.name).exists()
}

/// Ask every program at the point `status` how it stands, all at once.
pub fn collect(center: &Center, cwd: &Path) -> Result<Value> {
    let programs = programs(center)?;
    if programs.is_empty() {
        return Ok(json!([]));
    }
    let limit = center.git.config_secs(TIMEOUT_KEY, DEFAULT_TIMEOUT_SECS);
    let pid = std::process::id();
    let needs_spawn = programs.iter().any(|p| !has_status_file(&center.dir, p));
    if needs_spawn {
        center.done();
        // What an `aigit status` killed while it asked left behind: none runs
        // anywhere near this long.
        exec::sweep(
            &center.dir,
            "status-",
            Duration::from_secs(3600).max(limit * 2),
        );
    }

    let at = &exec::Places::of(center);
    if programs.len() == 1 {
        let one = query_one(&programs[0], 0, cwd, at, limit, pid);
        return Ok(Value::Array(vec![one]));
    }

    let lock_ctx = LockContext::capture();
    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = programs
            .iter()
            .enumerate()
            .map(|(idx, program)| {
                let lock_ctx = &lock_ctx;
                scope.spawn(move || {
                    let _locks = lock_ctx.enter();
                    query_one(program, idx, cwd, at, limit, pid)
                })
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
    program: &exec::Program,
    idx: usize,
    cwd: &Path,
    at: &exec::Places,
    limit: Duration,
    pid: u32,
) -> Value {
    let name = program.name.as_str();
    if !name.is_empty() && exec::plain(name) {
        let path = status_file(&at.data_dir, name);
        match fs::read_to_string(&path) {
            Ok(text) => return parse_json(name, &text),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return fail_entry(name, format!("读不出 {}：{e}", path.display())),
        }
    }
    let mut cmd = match program.command(POINT, exec::Called::Status, at) {
        Ok(cmd) => cmd,
        Err(why) => return fail_entry(name, why.message),
    };
    if !name.is_empty() {
        cmd.arg("--json");
    }
    cmd.current_dir(cwd);
    let part = if name.is_empty() { "hook" } else { name };
    let scratch = match exec::scratch(&at.data_dir, &format!("status-{pid}-{idx}-{part}")) {
        Ok(scratch) => scratch,
        Err(e) => return fail_entry(name, e.message),
    };
    match exec::run(cmd, &scratch, "", limit, &|| Ok(false)) {
        Err(e) => fail_entry(name, e.message),
        Ok(exec::Ran::Exited {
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
                let said = exec::tail(said.trim(), 200);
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
    let mut result = json!({
        "name": name,
        "ok": true,
        "error": Value::Null,
        "alarm_count": alarms.len(),
        "alarms": alarms,
        "held_count": held.len(),
        "held": held,
    });
    if val["notifications"].is_array() {
        result["notifications"] = val["notifications"].clone();
    }
    result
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

#[cfg(test)]
mod tests {
    use super::collect;
    use crate::center::Center;
    use crate::workdir::WorkDir;
    use aigit_core::platform::{self, LockGuard};
    use serde_json::Value;
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use std::sync::Barrier;

    fn run_git(root: &Path, dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .env("HOME", root)
            .env("XDG_CONFIG_HOME", root.join(".config"))
            .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write_lock_dump_plugin(bin_dir: &Path, name: &str, out_file: &Path) {
        let script = format!(
            "printf '%s' \"${{AIGIT_LOCKS:-}}\" > '{}'\nprintf '{{\"ok\":true,\"alarms\":[],\"held\":[]}}\\n'\n",
            out_file.display()
        );
        platform::write_shell_script(&bin_dir.join(format!("aigit-{name}")), &script).unwrap();
    }

    #[test]
    fn parallel_status_plugins_inherit_caller_locks_without_leaking_sibling_locks() {
        let root = std::env::temp_dir().join(format!(
            "aigit-test-plugin-status-locks-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let repo = root.join("repo");
        let w1 = root.join("w1");
        let w2 = root.join("w2");
        let bin = root.join("bin");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&bin).unwrap();

        run_git(&root, &repo, &["init", "-q", "-b", "main"]);
        run_git(&root, &repo, &["config", "user.name", "tester"]);
        run_git(
            &root,
            &repo,
            &["config", "user.email", "tester@example.invalid"],
        );
        fs::write(repo.join("f.txt"), "base\n").unwrap();
        run_git(&root, &repo, &["add", "f.txt"]);
        run_git(&root, &repo, &["commit", "-q", "-m", "init"]);
        run_git(
            &root,
            &repo,
            &["worktree", "add", "-q", "-b", "b1", w1.to_str().unwrap()],
        );
        run_git(
            &root,
            &repo,
            &["worktree", "add", "-q", "-b", "b2", w2.to_str().unwrap()],
        );

        let common = Center::common_dir(&repo).unwrap();
        let center = Center::init(&common, &repo, Some("main")).unwrap();
        let out_a = root.join("locks-a.txt");
        let out_b = root.join("locks-b.txt");
        write_lock_dump_plugin(&bin, "alpha", &out_a);
        write_lock_dump_plugin(&bin, "beta", &out_b);
        run_git(
            &root,
            &repo,
            &["config", "aigit.pluginPath", bin.to_str().unwrap()],
        );
        run_git(&root, &repo, &["config", "--add", "aigit.status", "alpha"]);
        run_git(&root, &repo, &["config", "--add", "aigit.status", "beta"]);
        drop(center);

        // Part 1: Sibling thread holds `w1`'s workdir lock + an extra lock while
        // another thread runs `collect` (2 plugins -> `std::thread::scope`).
        // Neither plugin may inherit any lock held by the sibling thread.
        let sibling_lock = root.join("sibling.lock");
        let held = Barrier::new(2);
        let done = Barrier::new(2);
        std::thread::scope(|s| {
            let h1 = s.spawn(|| {
                let c1 = Center::open(&common).unwrap();
                let _wd = WorkDir::open(&c1, &w1).unwrap();
                let _extra = LockGuard::take(&sibling_lock).unwrap();
                held.wait();
                done.wait();
            });
            let h2 = s.spawn(|| {
                let c2 = Center::open(&common).unwrap();
                held.wait();
                let res = collect(&c2, &w2).unwrap();
                done.wait();
                let arr = res.as_array().unwrap();
                assert_eq!(arr.len(), 2, "{res}");
                assert!(arr.iter().all(|v| v["ok"] == Value::Bool(true)), "{res}");
            });
            h1.join().unwrap();
            h2.join().unwrap();
        });
        assert_eq!(
            fs::read_to_string(&out_a).unwrap(),
            "",
            "alpha leaked sibling lock"
        );
        assert_eq!(
            fs::read_to_string(&out_b).unwrap(),
            "",
            "beta leaked sibling lock"
        );

        // Part 2: Caller thread holds a lock and calls `collect` (2 plugins ->
        // `std::thread::scope`). Both plugins must inherit the caller's lock.
        let caller_lock = root.join("caller.lock");
        let _guard = LockGuard::take(&caller_lock).unwrap();
        let c = Center::open(&common).unwrap();
        let res = collect(&c, &w2).unwrap();
        let arr = res.as_array().unwrap();
        assert_eq!(arr.len(), 2, "{res}");
        assert!(arr.iter().all(|v| v["ok"] == Value::Bool(true)), "{res}");
        for (name, path) in [("alpha", &out_a), ("beta", &out_b)] {
            let raw = fs::read_to_string(path).unwrap();
            assert!(
                raw.contains("caller.lock"),
                "{name} missed caller lock across thread::scope: `{raw}`"
            );
        }
        drop(_guard);
        let _ = fs::remove_dir_all(&root);
    }
}
