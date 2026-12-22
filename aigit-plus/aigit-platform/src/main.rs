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
