//! 跑 aigit：只经它的命令和 JSON 来往。

use serde_json::Value;
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::OnceLock;

pub mod identity;
mod session;
pub use session::{SessionDelivery, SessionOutcome, SessionReport, SessionRoute};

pub use crate::plugin_path::{
    PLUGIN_PATH_KEY, PluginLocator, find_plugin, find_plugin_in_dirs, parse_plugin_paths,
    plugin_paths,
};
pub use crate::registration::{
    RegistrationItem, RegistrationReport, RegistrationSpec, check_points, check_points_from_pairs,
    check_points_in_dirs, check_registration, format_registration_from_json,
};
pub use crate::tell::{
    TellAction, TellExec, TellOutcome, TellReport, TellReq, TellTarget, send_tell, send_tell_with,
};

/// 和主干冲突时给正在干活的 agent 的统一做法（aigit-agent、aigit-crosscheck 共用）。
pub const MERGE_MAIN: &str =
    "运行 aigit merge 把主干并进来，在文件里解完冲突标记后运行 aigit sync。";

/// hook 与隔离上下文环境变量（与内核及 `docs/plugins/environment.md` 同一份 5 项清单）。
/// 脱离当前调用活在后台的程序（守护进程、worker、远端 `serve` 管道）启动前统一清掉这 5 个。
pub const HOOK_ENV_VARS: [&str; 5] = [
    "AIGIT_DIR",
    "AIGIT_HOOK",
    "AIGIT_NESTED",
    "AIGIT_IN_PLUGIN_STATUS",
    "AIGIT_LOCKS",
];

/// 清掉会带偏子进程仓库定位和 hook 上下文的环境变量（7 项 `LOCATION_VARS` + 5 项 `HOOK_ENV_VARS`）。
pub fn clear_detached_env(cmd: &mut Command) {
    for var in crate::git::LOCATION_VARS {
        cmd.env_remove(var);
    }
    for var in HOOK_ENV_VARS {
        cmd.env_remove(var);
    }
}

static DEFAULT_EXE: OnceLock<OsString> = OnceLock::new();

/// 登记进程内默认的 `aigit` 路径（仅在 `AIGIT_EXE` 环境变量未设时生效，
/// 供测试辅助一次性指向本次编出的 `aigit`，避免多线程测试中并发修改进程环境变量）。
pub fn set_default_exe(path: impl Into<OsString>) {
    let _ = DEFAULT_EXE.set(path.into());
}

/// 叫起我们的那个 aigit：优先读 `AIGIT_EXE`（由 aigit 调插件时注入）；未设时取进程内登记的
/// 默认路径；再看当前程序同目录下的 `aigit`（如安装包 `bin/`）；都没有才查 `PATH`。
pub fn exe() -> OsString {
    if let Some(v) = std::env::var_os("AIGIT_EXE")
        && !v.is_empty()
    {
        return v;
    }
    if let Some(v) = DEFAULT_EXE.get() {
        return v.clone();
    }
    if let Some(sibling) = sibling_aigit() {
        return sibling.into_os_string();
    }
    OsString::from("aigit")
}

fn sibling_aigit() -> Option<std::path::PathBuf> {
    if let Ok(invoked) = crate::platform::invoked_exe()
        && let Some(dir) = invoked.parent()
        && let Some(found) = crate::platform::find_in_dir(dir, "aigit")
    {
        return Some(found);
    }
    let real = std::env::current_exe().ok()?;
    let dir = real.parent()?;
    crate::platform::find_in_dir(dir, "aigit")
}

/// 在 `cwd` 里准备一条 aigit 命令，允许指定可执行路径（`None` 时走 `exe()`）；
/// 去掉全部指向别处仓库的 git 环境变量和 `AIGIT_DIR`，保留 `AIGIT_HOOK` 等调用上下文。
pub fn command_with(cwd: &Path, exe_override: Option<&OsStr>) -> Command {
    let program = exe_override.map(OsString::from).unwrap_or_else(exe);
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd);
    for var in crate::git::LOCATION_VARS {
        cmd.env_remove(var);
    }
    cmd.env_remove("AIGIT_DIR");
    cmd
}

/// 在 `cwd` 里准备一条 aigit 命令，去掉全部指向别处仓库的 git 环境变量和 `AIGIT_DIR`。
pub fn command(cwd: &Path) -> Command {
    command_with(cwd, None)
}

/// 跑起来等它结束；`input` 另起线程写进标准输入，避免双向管道写满死锁。
/// 没能启动时返回 `aigit` 错误（含程序名）。
pub fn output_result(cmd: &mut Command, input: Option<&[u8]>) -> crate::Result<crate::git::Out> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let out = crate::util::spawn_with_input(cmd, input)
        .map_err(|e| crate::Error::new("aigit", format!("无法启动 {program}：{e}")))?;
    Ok(crate::git::Out {
        code: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// 跑起来等它结束；`input` 另起线程写进标准输入，避免双向管道写满死锁。没能运行是 `None`。
pub fn output(cmd: &mut Command, input: Option<&[u8]>) -> Option<Output> {
    crate::util::spawn_with_input(cmd, input).ok()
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

/// 插件在 aigit 里登记的钩子点：命令行选项与 git 配置键只写这一处，
/// 供 `install`、`uninstall` 和 `--help` 共用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    PreLand,
    OnEvent,
    Status,
}

impl Point {
    /// 传给 `aigit plugin add|remove` 的选项。
    pub const fn flag(self) -> &'static str {
        match self {
            Self::PreLand => "--pre-land",
            Self::OnEvent => "--on-event",
            Self::Status => "--status",
        }
    }

    /// 写进 git 配置的键名。
    pub const fn config_key(self) -> &'static str {
        match self {
            Self::PreLand => "aigit.preLand",
            Self::OnEvent => "aigit.onEvent",
            Self::Status => "aigit.status",
        }
    }
}

/// 把一组登记点拼成给人看的配置键清单（如 `"aigit.onEvent 和 aigit.status"`）。
pub fn format_point_keys(points: &[Point]) -> String {
    let keys: Vec<&str> = points.iter().map(|p| p.config_key()).collect();
    match keys.as_slice() {
        [] => String::new(),
        [only] => (*only).to_string(),
        [a, b] => format!("{a} 和 {b}"),
        many => many.join("、"),
    }
}

/// 把一组登记点拼成 `aigit plugin add|remove` 的选项串（如 `"--on-event --status"`）。
pub fn format_point_flags(points: &[Point]) -> String {
    points
        .iter()
        .map(|p| p.flag())
        .collect::<Vec<_>>()
        .join(" ")
}

/// 经 `aigit plugin add|remove` 把插件登记到 `points` 清单或撤掉。
pub fn set_registered_points(
    cwd: &Path,
    name: &str,
    points: &[Point],
    on: bool,
) -> crate::Result<Value> {
    set_registered_points_with_events(cwd, name, points, &[], on)
}

/// 经 `aigit plugin add|remove` 把插件登记到 `points` 清单或撤掉；登记且包含
/// [`Point::OnEvent`] 时一并传入 `--events <种类>` 只订阅关心的事件种类。
pub fn set_registered_points_with_events(
    cwd: &Path,
    name: &str,
    points: &[Point],
    events: &[&str],
    on: bool,
) -> crate::Result<Value> {
    let mut flags: Vec<&str> = points.iter().map(|p| p.flag()).collect();
    if on && points.contains(&Point::OnEvent) {
        for kind in events {
            flags.push("--events");
            flags.push(kind);
        }
    }
    set_points(cwd, name, &flags, on)
}

/// 检查本插件依赖的其他插件是否都已安装且在当前仓库启用。
/// 任一缺失时返回 `missing_dependency`，指明缺少哪个插件与补齐命令。
pub fn require_plugins(
    git: &crate::git::Git,
    cwd: &Path,
    consumer: &str,
    required: &[&str],
) -> crate::Result<()> {
    if required.is_empty() {
        return Ok(());
    }
    let locator = PluginLocator::load(git);
    for &dep in required {
        let Some(program) = locator.find(dep) else {
            return crate::err(
                "missing_dependency",
                format!(
                    "aigit-{consumer} 依赖插件 {dep}，未找到 aigit-{dep}；请先运行 aigit plugins install {dep} 并运行 aigit {dep} install"
                ),
            );
        };
        let mut cmd = Command::new(&program);
        cmd.current_dir(cwd).args(["status", "--json"]);
        clear_detached_env(&mut cmd);
        let out = output(&mut cmd, None);
        let installed = out.as_ref().is_some_and(|o| {
            o.status.success()
                && serde_json::from_slice::<Value>(&o.stdout)
                    .ok()
                    .is_some_and(|v| v["installed"] == Value::Bool(true))
        });
        if !installed {
            return crate::err(
                "missing_dependency",
                format!(
                    "aigit-{consumer} 依赖插件 {dep}，但 {dep} 尚未在当前仓库启用；请先运行 aigit {dep} install"
                ),
            );
        }
    }
    Ok(())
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
    set_points_with(&mut command(cwd), name, points, on)
}

/// 与 `set_points` 共用登记与错误处理，允许调用方为这一次命令指定安装环境。
pub fn set_points_with(
    cmd: &mut Command,
    name: &str,
    points: &[&str],
    on: bool,
) -> crate::Result<Value> {
    let mut args = vec!["plugin", if on { "add" } else { "remove" }, name];
    args.extend_from_slice(points);
    args.push("--json");
    let out = output(cmd.args(&args), None);
    crate::git::clear_queries();
    let Some(out) = out else {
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
    let code: Cow<'static, str> = value["error"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| Cow::Owned(s.to_string()))
        .unwrap_or(Cow::Borrowed("aigit"));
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

/// 测试占位只让主干暂缓并入工作目录。自动落地可照常排队，不能替测试放开这个键。
const EXEC_HOLD_PREFIX: &str = "aigit-test-exec-";
/// `aigit-run` 的占位，含义相同，见 docs/plus/run.md。
const RUN_HOLD_PREFIX: &str = "aigit-run-";

pub fn exec_hold_key(invocation: u64) -> String {
    format!("{EXEC_HOLD_PREFIX}{invocation:016x}")
}

pub fn is_exec_hold(key: &str) -> bool {
    [EXEC_HOLD_PREFIX, RUN_HOLD_PREFIX]
        .iter()
        .find_map(|prefix| key.strip_prefix(prefix))
        .is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// 占着工作目录 `dir` 一阵（`aigit -C <dir> hold <key> --for <秒>`）：这期间主干的
/// 新内容不自动并进来，到时自动放开；`secs` 是 `None` 时放开这个 key 的占用
/// （`aigit -C <dir> hold --release <key>`）。后台命令、构建、测试在用目录时用它，不用自己起进程占锁。回答有
/// `held`、`holds`（每项 `key`、`until`、`left`）。
pub fn hold(dir: &Path, key: &str, secs: Option<u64>) -> crate::Result<Value> {
    let secs = secs.map(|secs| secs.to_string());
    let mut args = vec!["hold"];
    match &secs {
        Some(secs) => args.extend([key, "--for", secs.as_str()]),
        None => args.extend(["--release", key]),
    }
    args.push("--json");
    match json(dir, &args) {
        Some((true, value)) if crate::center::is_ok_response(&value) => Ok(value),
        Some((_, value)) => {
            let code: Cow<'static, str> = value["error"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| Cow::Owned(s.to_string()))
                .unwrap_or(Cow::Borrowed("aigit"));
            let message = value["message"].as_str().unwrap_or("aigit hold 没有成功");
            crate::err(code, message.to_string())
        }
        None => crate::err("aigit", "没能运行 aigit hold"),
    }
}

#[cfg(test)]
mod tests {
    use super::parse_change_dir;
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

    #[cfg(unix)]
    #[test]
    fn set_points_preserves_unknown_error_codes_verbatim() {
        const CHILD: &str = "AIGIT_KIT_SET_POINTS_ERR_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let dir = std::path::PathBuf::from(std::env::var_os("AIGIT_KIT_TEST_DIR").unwrap());
            let err = super::set_points(&dir, "demo", &["--status"], true).unwrap_err();
            assert_eq!(err.code, "plugin_not_found");
            assert_eq!(err.message, "找不到插件程序");
            return;
        }

        let tmp = std::env::temp_dir().join(format!(
            "aigit-kit-set-points-{}-{}",
            std::process::id(),
            crate::now()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let fake = tmp.join("fake-aigit");
        std::fs::write(
            &fake,
            "#!/bin/sh\nprintf '{\"ok\":false,\"error\":\"plugin_not_found\",\"message\":\"找不到插件程序\"}\\n'\nexit 1\n",
        )
        .unwrap();
        crate::platform::set_executable(&fake).unwrap();

        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "aigit::tests::set_points_preserves_unknown_error_codes_verbatim",
                "--exact",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("AIGIT_KIT_TEST_DIR", &tmp)
            .env("AIGIT_EXE", &fake)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&tmp);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "child failed: {text}");
        assert!(text.contains("1 passed"), "child did not run test: {text}");
    }

    #[test]
    fn default_exe_is_used_when_env_unset_and_overridden_by_aigit_exe() {
        const CHILD: &str = "AIGIT_KIT_DEFAULT_EXE_CHILD";
        if let Ok(mode) = std::env::var(CHILD) {
            super::set_default_exe("/built/target/debug/aigit");
            match mode.as_str() {
                "unset" => assert_eq!(
                    super::exe(),
                    std::ffi::OsStr::new("/built/target/debug/aigit")
                ),
                "override" => assert_eq!(super::exe(), std::ffi::OsStr::new("/explicit/aigit")),
                other => panic!("unexpected mode {other}"),
            }
            return;
        }

        let run = |mode: &str, env_val: Option<&str>| {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "aigit::tests::default_exe_is_used_when_env_unset_and_overridden_by_aigit_exe",
                "--exact",
                "--nocapture",
            ])
            .env(CHILD, mode);
            match env_val {
                Some(v) => {
                    cmd.env("AIGIT_EXE", v);
                }
                None => {
                    cmd.env_remove("AIGIT_EXE");
                }
            }
            let out = cmd.output().unwrap();
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(out.status.success(), "mode {mode} failed: {text}");
            assert!(text.contains("1 passed"), "child did not run: {text}");
        };
        run("unset", None);
        run("override", Some("/explicit/aigit"));
    }
}
