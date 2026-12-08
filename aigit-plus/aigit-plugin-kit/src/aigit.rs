//! 跑 aigit：只经它的命令和 JSON 来往。

use serde_json::Value;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

/// 叫起我们的那个 aigit（`AIGIT_EXE`）；没有就用 PATH 上的。
pub fn exe() -> OsString {
    match std::env::var_os("AIGIT_EXE") {
        Some(v) if !v.is_empty() => v,
        _ => OsString::from("aigit"),
    }
}

/// 在 `cwd` 里跑一条 aigit，`input` 写进它的标准输入。不带 `GIT_DIR`：aigit
/// 自己从目录找仓库。没能运行是 `None`。
pub fn run(cwd: &Path, args: &[&str], input: Option<&[u8]>) -> Option<Output> {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = Command::new(exe())
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
        let _ = stdin.write_all(input);
    }
    child.wait_with_output().ok()
}

/// 跑一条 aigit：退出码是不是 0，标准输出读成的 JSON（读不出是 `null`）。
pub fn json(cwd: &Path, args: &[&str]) -> Option<(bool, Value)> {
    let out = run(cwd, args, None)?;
    let json = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    Some((out.status.success(), json))
}

fn parse_change_dir(dir: &Value) -> Result<String, &'static str> {
    match (dir["path"].as_str(), dir["gone"].as_bool()) {
        (Some(path), Some(false)) => Ok(path.to_string()),
        (_, Some(true)) => Err("dir_gone"),
        (Some(_), None) => Err("dir_remote"),
        (None, _) => Err("dir_unknown"),
    }
}

/// 改动的工作目录：中心记着改动是从哪个目录交上来的，改动关了也记着。
/// `Err` 说为什么没有：`dir_gone`（目录没了）、`dir_remote`（目录在别的机器上，
/// `dir.gone` 是 `null`）或 `dir_unknown`（交的时候没带目录，或者 `aigit show` 没成）。
pub fn change_dir(cwd: &Path, change: &str) -> Result<String, &'static str> {
    let shown = json(cwd, &["show", change, "--json"]).filter(|(ok, _)| *ok);
    let dir = shown
        .as_ref()
        .map_or(&Value::Null, |(_, shown)| &shown["dir"]);
    parse_change_dir(dir)
}

/// 改动的目录在哪：在这台机器上，或者在别的机器上（`dir.gone` 是 `null`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Here(String),
    Remote { machine: String, path: String },
}

fn parse_change_place(dir: &Value) -> Result<Place, &'static str> {
    match (
        parse_change_dir(dir),
        dir["machine"].as_str(),
        dir["path"].as_str(),
    ) {
        (Ok(path), _, _) => Ok(Place::Here(path)),
        (Err("dir_remote"), Some(machine), Some(path)) => Ok(Place::Remote {
            machine: machine.to_string(),
            path: path.to_string(),
        }),
        (Err("dir_remote"), None, _) => Err("dir_unknown"),
        (Err(why), _, _) => Err(why),
    }
}

/// 同 `change_dir`，目录在别的机器上时也给出那台机器和目录（不报 `dir_remote`），
/// 给要经多机同步的信箱把话送过去的插件用。
pub fn change_place(cwd: &Path, change: &str) -> Result<Place, &'static str> {
    let shown = json(cwd, &["show", change, "--json"]).filter(|(ok, _)| *ok);
    let dir = shown
        .as_ref()
        .map_or(&Value::Null, |(_, shown)| &shown["dir"]);
    parse_change_place(dir)
}

/// `aigit -C <dir> agent tell --key <key> <args…>`：经 aigit-agent 把话交给 `dir`
/// 里的 agent（或撤掉、确认）。没能运行是 `None`。
pub fn tell(
    cwd: &Path,
    dir: &str,
    key: &str,
    args: &[&str],
    input: Option<&[u8]>,
) -> Option<Output> {
    let head = ["-C", dir, "agent", "tell", "--key", key];
    run(cwd, &[&head[..], args].concat(), input)
}

/// 经 `aigit plugin add|remove <name> --on-event --json` 登记或撤掉事件插件，
/// 返回 `{"ok": true, "installed": <bool>, "changed": <bool>}`。
pub fn set_on_event(cwd: &Path, name: &str, on: bool) -> crate::Result<Value> {
    let args: &[&str] = if on {
        &["plugin", "add", name, "--on-event", "--json"]
    } else {
        &["plugin", "remove", name, "--on-event", "--json"]
    };
    let Some(out) = run(cwd, args, None) else {
        return crate::err("aigit", "没能运行 aigit");
    };
    let value: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if out.status.success() && value["ok"] == Value::Bool(true) {
        return Ok(serde_json::json!({
            "ok": true,
            "installed": value["installed"].as_bool().unwrap_or(on),
            "changed": value["changed"].as_bool().unwrap_or(false),
        }));
    }
    let code = match value["error"].as_str() {
        Some("not_a_repo") => "not_a_repo",
        Some("usage") => "usage",
        Some("git") => "git",
        _ => "aigit",
    };
    let msg = value["message"]
        .as_str()
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let err = String::from_utf8_lossy(&out.stderr);
            let err = err.trim();
            if err.is_empty() {
                format!("aigit {} 失败", args.join(" "))
            } else {
                err.to_string()
            }
        });
    crate::err(code, msg)
}

#[cfg(test)]
mod tests {
    use super::{Place, parse_change_dir, parse_change_place};
    use serde_json::{Value, json};

    #[test]
    fn change_dir_handles_local_gone_remote_and_missing() {
        let local = json!({"machine": "m1", "path": "/work/a", "gone": false});
        assert_eq!(parse_change_dir(&local), Ok("/work/a".to_string()));

        let gone = json!({"machine": "m1", "path": "/work/a", "gone": true});
        assert_eq!(parse_change_dir(&gone), Err("dir_gone"));

        let remote = json!({"machine": "m2", "path": "/work/a", "gone": null});
        assert_eq!(parse_change_dir(&remote), Err("dir_remote"));

        let remote_omitted = json!({"machine": "m2", "path": "/work/a"});
        assert_eq!(parse_change_dir(&remote_omitted), Err("dir_remote"));

        assert_eq!(parse_change_dir(&Value::Null), Err("dir_unknown"));
        assert_eq!(parse_change_dir(&json!({})), Err("dir_unknown"));
        assert_eq!(
            parse_change_dir(&json!({"path": null, "gone": false})),
            Err("dir_unknown")
        );
    }

    #[test]
    fn change_place_says_which_machine() {
        let local = json!({"machine": "m1", "path": "/work/a", "gone": false});
        assert_eq!(
            parse_change_place(&local),
            Ok(Place::Here("/work/a".to_string()))
        );
        let remote = json!({"machine": "m2", "path": "/work/a", "gone": null});
        let far = Place::Remote {
            machine: "m2".to_string(),
            path: "/work/a".to_string(),
        };
        assert_eq!(parse_change_place(&remote), Ok(far));
        let gone = json!({"machine": "m1", "path": "/work/a", "gone": true});
        assert_eq!(parse_change_place(&gone), Err("dir_gone"));
        let nameless = json!({"path": "/work/a", "gone": null});
        assert_eq!(parse_change_place(&nameless), Err("dir_unknown"));
        assert_eq!(parse_change_place(&Value::Null), Err("dir_unknown"));
    }
}
