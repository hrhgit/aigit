//! 跑 aigit：只经它的命令和 JSON 来往。

use serde_json::Value;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

pub use crate::tell::{
    MailExpect, MailState, TellAction, TellExec, TellOutcome, TellReport, TellReq, TellTarget,
    send_tell, send_tell_with, upstream_mail_state, upstream_mail_state_checked,
};

/// hook 与隔离上下文环境变量（与内核及 `docs/plugins/environment.md` 同一份 4 项清单）。
/// 脱离当前调用活在后台的程序（守护进程、worker、远端 `serve` 管道）启动前统一清掉这 4 个。
pub const HOOK_ENV_VARS: [&str; 4] = [
    "AIGIT_DIR",
    "AIGIT_HOOK",
    "AIGIT_NESTED",
    "AIGIT_IN_PLUGIN_STATUS",
];

/// 清掉会带偏子进程仓库定位和 hook 上下文的环境变量（7 项 `LOCATION_VARS` + 4 项 `HOOK_ENV_VARS`）。
pub fn clear_detached_env(cmd: &mut Command) {
    for var in crate::git::LOCATION_VARS {
        cmd.env_remove(var);
    }
    for var in HOOK_ENV_VARS {
        cmd.env_remove(var);
    }
}

/// 叫起我们的那个 aigit（`AIGIT_EXE`）；没有就用 PATH 上的。
pub fn exe() -> OsString {
    match std::env::var_os("AIGIT_EXE") {
        Some(v) if !v.is_empty() => v,
        _ => OsString::from("aigit"),
    }
}

/// 在 `cwd` 里准备一条 aigit 命令，去掉全部指向别处仓库的 git 环境变量和 `AIGIT_DIR`。
pub fn command(cwd: &Path) -> Command {
    let mut cmd = Command::new(exe());
    cmd.current_dir(cwd);
    for var in crate::git::LOCATION_VARS {
        cmd.env_remove(var);
    }
    cmd.env_remove("AIGIT_DIR");
    cmd
}

/// 跑起来等它结束；`input` 另起线程写进标准输入，避免双向管道写满死锁。没能运行是 `None`。
pub fn output(cmd: &mut Command, input: Option<&[u8]>) -> Option<Output> {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = cmd
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    // 另起一个线程写：输入和输出都大时，一边写一边读才不会互相等住。
    let writer = input.map(|data| {
        let mut stdin = child.stdin.take().expect("piped stdin");
        let data = data.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        })
    });
    let out = child.wait_with_output().ok();
    if let Some(w) = writer {
        let _ = w.join();
    }
    out
}

/// 在 `cwd` 里跑一条 aigit，`input` 写进它的标准输入。去掉所有 git 仓库位置环境变量，
/// 让 aigit 自己从目录找仓库。没能运行是 `None`。
pub fn run(cwd: &Path, args: &[&str], input: Option<&[u8]>) -> Option<Output> {
    let mut cmd = command(cwd);
    cmd.args(args);
    output(&mut cmd, input)
}

/// 跑一条 aigit：退出码是不是 0，标准输出读成的 JSON（读不出是 `null`）。
pub fn json(cwd: &Path, args: &[&str]) -> Option<(bool, Value)> {
    let out = run(cwd, args, None)?;
    let json = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    Some((out.status.success(), json))
}

/// 从 `aigit show --json` 的 `dir` 字段解析本机工作目录，区分本机、已删（`dir_gone`）、
/// 远端机器（`dir_remote`）与缺失（`dir_unknown`）。
pub fn parse_change_dir(dir: &Value) -> Result<String, &'static str> {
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

pub fn parse_change_place(dir: &Value) -> Result<Place, &'static str> {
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

/// 解析 `tell` 子进程输出：成功返回 `Ok(())`，否则区分 `no_agent`（未安装 `aigit-agent`）
/// 与 `tell_failed`（调用或送达失败）。
pub fn classify_tell_output(out: Option<&Output>) -> Result<(), &'static str> {
    let Some(out) = out else {
        return Err("tell_failed");
    };
    let json: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if out.status.success() && json["ok"] != Value::Bool(false) {
        return Ok(());
    }
    let missing_agent = json["error"].as_str() == Some("plugin_not_found")
        || json["message"]
            .as_str()
            .is_some_and(|m| m.contains("没有找到程序 aigit-agent"))
        || String::from_utf8_lossy(&out.stderr).contains("没有找到程序 aigit-agent");
    if missing_agent {
        Err("no_agent")
    } else {
        Err("tell_failed")
    }
}

/// 经 `aigit -C <dir> agent tell --key <key> <args…>` 交话或撤话，区分 `no_agent` 与 `tell_failed`。
pub fn tell_result(
    cwd: &Path,
    dir: &str,
    key: &str,
    args: &[&str],
    input: Option<&[u8]>,
) -> Result<(), &'static str> {
    let out = tell(cwd, dir, key, args, input);
    classify_tell_output(out.as_ref())
}

/// 经 `aigit plugin add|remove <name> --on-event --json` 登记或撤掉事件插件，
/// 返回 `{"ok": true, "installed": <bool>, "changed": <bool>}`。
pub fn set_on_event(cwd: &Path, name: &str, on: bool) -> crate::Result<Value> {
    set_points(cwd, name, &["--on-event"], on)
}

/// 经 `aigit plugin add|remove <name> <点…> --json` 把插件登记到这几个点或撤掉；点写成
/// 命令行的样子：`--on-event`、`--pre-land`、`--status`（`aigit status` 问它的情况，
/// 插件有 `status --json` 才登记）。登记时 aigit 记下程序在哪，以后谁来叫都找同一个。
/// 返回 `{"ok": true, "installed": <bool>, "changed": <bool>}`。
pub fn set_points(cwd: &Path, name: &str, points: &[&str], on: bool) -> crate::Result<Value> {
    let mut args = vec!["plugin", if on { "add" } else { "remove" }, name];
    args.extend_from_slice(points);
    args.push("--json");
    let Some(out) = run(cwd, &args, None) else {
        return crate::err("aigit", "没能运行 aigit");
    };
    let value: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if out.status.success() && value["ok"] == Value::Bool(true) {
        let mut res = serde_json::json!({
            "ok": true,
            "installed": value["installed"].as_bool().unwrap_or(on),
            "changed": value["changed"].as_bool().unwrap_or(false),
        });
        if let Some(still) = value.get("still").filter(|v| v.is_array()) {
            res["still"] = still.clone();
        }
        return Ok(res);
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

/// 占着工作目录 `dir` 一阵（`aigit -C <dir> hold --key <key> --for <秒>`）：这期间主干的
/// 新内容不自动并进来，到时自动放开；`secs` 是 `None` 时放开这个 key 的占用
/// （`--release`）。后台命令、构建、测试在用目录时用它，不用自己起进程占锁。回答有
/// `held`、`holds`（每项 `key`、`until`、`left`）。
pub fn hold(dir: &Path, key: &str, secs: Option<u64>) -> crate::Result<Value> {
    let secs = secs.map(|secs| secs.to_string());
    let mut args = vec!["hold", "--key", key];
    match &secs {
        Some(secs) => args.extend(["--for", secs.as_str()]),
        None => args.push("--release"),
    }
    args.push("--json");
    match json(dir, &args) {
        Some((true, value)) => Ok(value),
        Some((false, value)) => {
            let message = value["message"].as_str().unwrap_or("aigit hold 没有成功");
            crate::err("aigit", message.to_string())
        }
        None => crate::err("aigit", "没能运行 aigit hold"),
    }
}

/// `pre-land` 的回答（`docs/plugins/pre-land.md`）：`decision` 是 `allow`、`deny` 或
/// `pending`；`paths` 是这个回答说的文件（空的不写）；`ask_cancel` 说请求拿到了别处、
/// 取消之前要先问这个插件（只对 `pending` 有用，它会以 `stage: "cancel"` 再被问）。
pub fn pre_land_answer(decision: &str, reason: &str, paths: &[&str], ask_cancel: bool) -> Value {
    let mut said = serde_json::json!({"decision": decision, "reason": reason});
    if !paths.is_empty() {
        said["paths"] = serde_json::json!(paths);
    }
    if ask_cancel {
        said["ask_cancel"] = Value::Bool(true);
    }
    said
}

#[cfg(test)]
mod tests {
    use super::{Place, classify_tell_output, parse_change_dir, parse_change_place};
    use serde_json::{Value, json};
    use std::process::Output;

    #[test]
    fn classify_tell_output_distinguishes_ok_no_agent_and_failed() {
        let mk = |ok: bool, stdout: &[u8], stderr: &[u8]| {
            let status = crate::git::command(std::path::Path::new("."))
                .args(if ok {
                    &["--version"][..]
                } else {
                    &["rev-parse", "--verify", "nope"][..]
                })
                .output()
                .unwrap()
                .status;
            Output {
                status,
                stdout: stdout.to_vec(),
                stderr: stderr.to_vec(),
            }
        };
        assert_eq!(classify_tell_output(None), Err("tell_failed"));
        assert_eq!(classify_tell_output(Some(&mk(true, b"", b""))), Ok(()));
        assert_eq!(
            classify_tell_output(Some(&mk(true, br#"{"ok":true}"#, b""))),
            Ok(())
        );
        assert_eq!(
            classify_tell_output(Some(&mk(true, br#"{"ok":false}"#, b""))),
            Err("tell_failed")
        );
        assert_eq!(
            classify_tell_output(Some(&mk(
                false,
                b"",
                "不认识的命令：agent（也没有找到程序 aigit-agent）\n".as_bytes()
            ))),
            Err("no_agent")
        );
        assert_eq!(
            classify_tell_output(Some(&mk(
                false,
                br#"{"ok":false,"error":"plugin_not_found","message":"missing"}"#,
                b""
            ))),
            Err("no_agent")
        );
        assert_eq!(
            classify_tell_output(Some(&mk(false, b"", b"busy lock"))),
            Err("tell_failed")
        );
    }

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

    #[test]
    fn command_strips_all_git_location_vars() {
        let cmd = super::command(std::path::Path::new("."));
        let removed: Vec<_> = cmd
            .get_envs()
            .filter_map(|(k, v)| v.is_none().then_some(k.to_string_lossy().into_owned()))
            .collect();
        for var in crate::git::LOCATION_VARS {
            assert!(
                removed.iter().any(|k| k == var),
                "aigit::command did not strip {var}: {removed:?}"
            );
        }
        assert!(
            removed.iter().any(|k| k == "AIGIT_DIR"),
            "aigit::command did not strip AIGIT_DIR: {removed:?}"
        );
    }

    #[test]
    fn run_strips_location_vars_and_handles_large_bidirectional_stdin() {
        const CHILD: &str = "AIGIT_KIT_AIGIT_RUN_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let repo = std::path::PathBuf::from(std::env::var_os("AIGIT_KIT_TEST_REPO").unwrap());
            // 1. All 6 LOCATION_VARS were poisoned in the child env; `aigit::run` (pointing at git)
            //    must ignore them and discover `repo`'s own `.git`.
            let out = super::run(
                &repo,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                None,
            )
            .expect("git rev-parse via aigit::run");
            assert!(
                out.status.success(),
                "rev-parse failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let got = std::fs::canonicalize(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
            let expected = std::fs::canonicalize(repo.join(".git")).unwrap();
            assert_eq!(got, expected);

            // 2. Large stdin + simultaneous stdout (> 64 KiB pipe buffer) must not deadlock.
            let payload: Vec<u8> = (0..8192)
                .flat_map(|i| format!("line-{i:06}-0123456789abcdef\n").into_bytes())
                .collect();
            assert!(payload.len() > 200 * 1024);
            let echoed = super::run(&repo, &["stripspace"], Some(&payload))
                .expect("git stripspace via aigit::run");
            assert!(
                echoed.status.success(),
                "stripspace failed: {}",
                String::from_utf8_lossy(&echoed.stderr)
            );
            assert_eq!(echoed.stdout.len(), payload.len());
            assert_eq!(echoed.stdout, payload);
            return;
        }

        let tmp = std::env::temp_dir().join(format!(
            "aigit-kit-aigit-run-{}-{}",
            std::process::id(),
            crate::now()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let repo = tmp.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let init = crate::git::output(crate::git::command(&repo).args(["init", "-q"]), None)
            .expect("git init");
        assert_eq!(init.code, 0, "git init failed: {}", init.stderr);

        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "aigit::tests::run_strips_location_vars_and_handles_large_bidirectional_stdin",
            "--exact",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("AIGIT_KIT_TEST_REPO", &repo)
        .env("AIGIT_EXE", crate::platform::git_program());
        for var in crate::git::LOCATION_VARS {
            cmd.env(var, tmp.join(format!("poison-{var}")));
        }
        let out = cmd.output().unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "child failed: {text}");
        assert!(text.contains("1 passed"), "child did not run test: {text}");
    }
}
