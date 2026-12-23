//! Read-only platform facts. The same implementation is linked into other plugins.
use aigit_plugin_kit::{Global, Result, cli, fsutil, git, platform};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "aigit-platform",
    version,
    about = "查看本机能力与 Git 文件设置，不修改仓库或权限"
)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// 轻量检查，不遍历进程（默认）
    Status,
    /// 实际读取一次进程占用信息，只显示统计
    Check,
    /// 比较两个已有目录的实际位置，不授予写入权限
    SameDir { first: PathBuf, second: PathBuf },
    /// 内部接口：在需要时请求一次只读进程快照。
    #[command(hide = true)]
    ProcessTable {
        #[arg(long)]
        uid: Option<u32>,
        #[arg(long, hide = true)]
        caller_pid: Option<u32>,
        #[arg(long, conflicts_with = "elevated")]
        request_permission: bool,
        #[arg(long, hide = true)]
        elevated: bool,
    },
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = cli::parse(&[]);
    if let Err(e) = run(&cli.global, cli.cmd.unwrap_or(Cmd::Status)) {
        cli.global.fail("aigit-platform", &e, 1);
    }
}

fn run(global: &Global, cmd: Cmd) -> Result<()> {
    let dir = global.start()?;
    if let Cmd::SameDir { first, second } = cmd {
        let paths = [dir.join(first), dir.join(second)];
        for path in &paths {
            if !path.metadata()?.is_dir() {
                return aigit_plugin_kit::err("not_dir", "只能比较已有目录");
            }
        }
        let same = fsutil::same_dir(&paths[0], &paths[1]);
        global.say(
            json!({"ok":true, "same":same}),
            if same { "同一目录" } else { "不同目录" },
        );
        return Ok(());
    }
    if let Cmd::ProcessTable {
        uid,
        caller_pid,
        request_permission,
        elevated,
    } = cmd
    {
        #[cfg(unix)]
        let uid = uid.unwrap_or_else(platform::current_uid);
        #[cfg(not(unix))]
        let uid = uid.unwrap_or_default();
        let table = if elevated {
            let caller_pid = caller_pid.ok_or_else(|| {
                aigit_plugin_kit::Error::new("usage", "提权进程快照必须指定发起清理的进程")
            })?;
            #[cfg(unix)]
            if platform::current_uid() != 0 {
                return aigit_plugin_kit::err(
                    "permission_denied",
                    "进程快照辅助程序必须以管理员权限运行",
                );
            }
            let table = platform::read_process_table_for_uid(uid)
                .map_err(|issue| aigit_plugin_kit::Error::new(issue.code(), issue.description()))?;
            if !table.procs.iter().any(|process| process.pid == caller_pid) {
                return aigit_plugin_kit::err(
                    "unavailable",
                    "系统未返回发起清理进程的信息，未执行即时清理",
                );
            }
            if table.skipped > 0 {
                return aigit_plugin_kit::err(
                    "permission_denied",
                    "管理员权限仍无法读取完整的当前账号进程信息",
                );
            }
            table
        } else {
            match platform::complete_process_table() {
                Ok(table) => table,
                Err(issue)
                    if request_permission
                        && matches!(
                            issue,
                            platform::ProcessIssue::Partial
                                | platform::ProcessIssue::PermissionDenied
                        ) =>
                {
                    #[cfg(target_os = "macos")]
                    {
                        let caller_pid = caller_pid.ok_or_else(|| {
                            aigit_plugin_kit::Error::new("usage", "即时清理请求必须指定发起进程")
                        })?;
                        if std::env::var_os("AIGIT_PLATFORM_NO_ADMIN_PROMPT").is_some() {
                            return aigit_plugin_kit::err(
                                "permission_denied",
                                "测试环境已关闭管理员授权窗口",
                            );
                        }
                        let exe = std::env::current_exe()?;
                        let uid_text = uid.to_string();
                        let caller_text = caller_pid.to_string();
                        let dir_text = dir.to_str().ok_or_else(|| {
                            aigit_plugin_kit::Error::new(
                                "permission_denied",
                                "仓库路径不是 UTF-8，无法请求系统授权",
                            )
                        })?;
                        let out = platform::run_with_admin(
                            &exe,
                            &[
                                "-C",
                                dir_text,
                                "process-table",
                                "--uid",
                                &uid_text,
                                "--caller-pid",
                                &caller_text,
                                "--elevated",
                                "--json",
                            ],
                        )?;
                        if !out.status.success() {
                            let reason = String::from_utf8_lossy(&out.stderr).trim().to_string();
                            return aigit_plugin_kit::err(
                                "permission_denied",
                                if reason.is_empty() {
                                    "管理员辅助读取未完成或系统仍拒绝读取，未执行即时清理".into()
                                } else {
                                    format!(
                                        "管理员辅助读取未完成或系统仍拒绝读取，未执行即时清理：{reason}"
                                    )
                                },
                            );
                        }
                        let value: serde_json::Value = serde_json::from_slice(&out.stdout)
                            .map_err(|e| {
                                aigit_plugin_kit::Error::new("process_table", e.to_string())
                            })?;
                        let table: platform::ProcessTable = serde_json::from_value(
                            value.get("process_table").cloned().unwrap_or_default(),
                        )
                        .map_err(|e| {
                            aigit_plugin_kit::Error::new("process_table", e.to_string())
                        })?;
                        table
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        return aigit_plugin_kit::err(issue.code(), issue.description());
                    }
                }
                Err(issue) => {
                    return aigit_plugin_kit::err(issue.code(), issue.description());
                }
            }
        };
        global.say(
            json!({"ok":true, "process_table": table}),
            format!("已读取 {} 个进程", table.procs.len()),
        );
        return Ok(());
    }
    let full = matches!(cmd, Cmd::Check);
    let processes = if full {
        platform::read_process_table().map(Some)
    } else {
        platform::probe_process_table().map(|()| None)
    };
    let (state, detail, visible, skipped) = match processes {
        Ok(Some(table)) => {
            let (n, skipped) = (table.procs.len(), table.skipped);
            let state = if skipped == 0 { "available" } else { "partial" };
            (
                state,
                format!("读取到 {n} 个进程，{skipped} 个进程的信息不完整"),
                Some(n),
                Some(skipped),
            )
        }
        Ok(None) => (
            "ready",
            "进程检查可用，运行 aigit platform check 可查看实际统计".into(),
            None,
            None,
        ),
        Err(e) => (e.code(), e.description().to_owned(), None, None),
    };
    let settings = git_settings(&dir)?;
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let mut text = format!("{os} {arch}\n{detail}");
    for (key, value) in &settings {
        let setting = match value.as_bool() {
            Some(true) => "开启",
            Some(false) => "关闭",
            None => "未设置",
        };
        text.push_str(&format!("\n{key}  {setting}"));
    }
    global.say(
        json!({
            "ok": true, "os": os, "arch": arch, "wsl": platform::is_wsl(),
            "processes": {"checked": full, "state": state, "visible": visible, "skipped": skipped},
            "git": settings,
        }),
        text,
    );
    Ok(())
}

/// Ask Git to interpret the values (including valueless flags). An unset key
/// is not evidence about the filesystem, so it stays null.
fn git_settings(dir: &Path) -> Result<serde_json::Map<String, Value>> {
    let keys = ["filemode", "ignorecase", "precomposeunicode", "symlinks"];
    let mut settings = keys
        .iter()
        .map(|k| (format!("core.{k}"), Value::Null))
        .collect::<serde_json::Map<_, _>>();
    let mut cmd = git::command(dir);
    cmd.args([
        "config",
        "--null",
        "--type=bool",
        "--get-regexp",
        &format!(r"^core\.({})$", keys.join("|")),
    ]);
    let out = git::output(&mut cmd, None)?;
    if out.code == 1 {
        return Ok(settings);
    }
    for rec in out.checked(|| "读取 Git 文件设置".into())?.records() {
        if let Some((key, value)) = rec.split_once('\n')
            && let Some(entry) = settings.get_mut(key)
        {
            *entry = Value::Bool(git::parse_bool(key, Some(value))?);
        }
    }
    Ok(settings)
}
