//! User-global Antigravity (`agy`) plugin setup (`~/.gemini/config/plugins/aigit-agent/`).

use super::package::{PLUGIN_NAME, Package, check_no_standalone_hooks, real_dir_exists};
use aigit_host_agy::ID;
use aigit_host_kit::setup::{
    BundleState, Op, Report, Request, SetupError, format_host_failure, remove_marker, run_host_cmd,
};
use aigit_plugin_kit::{fsutil, owned::parents_real, platform};
use serde_json::{Value, json};
use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

const LOCK_NAME: &str = "aigit-agy.lock";
const MARKER_NAME: &str = "aigit-agy-managed.json";
const BUSY: &str = "其他仓库正在装卸 agy 全局插件，请稍后重试";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListEntry {
    Enabled,
    Disabled,
    Absent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GlobalState {
    Absent,
    Installed,
    Outdated,
    Disabled,
    Partial { listed: bool, on_disk: bool },
}

impl GlobalState {
    fn is_installed(self) -> bool {
        self == Self::Installed
    }
}

pub(super) struct ProjectGlobalProbe {
    pub(super) installed: bool,
}

fn global_paths() -> Result<(PathBuf, PathBuf, PathBuf, PathBuf, PathBuf), String> {
    let home = platform::home_dir()
        .filter(|p| p.is_absolute())
        .ok_or("无法确定用户主目录，没法定位 agy 全局插件目录")?;
    let config = home.join(".gemini").join("config");
    let plugins = config.join("plugins");
    let plugin_dir = plugins.join(PLUGIN_NAME);
    let marker = config.join(MARKER_NAME);
    Ok((home, config, plugins, plugin_dir, marker))
}

fn standalone_global_hooks(home: &Path) -> [PathBuf; 3] {
    [
        home.join(".gemini").join("hooks.json"),
        home.join(".gemini").join("antigravity").join("hooks.json"),
        home.join(".gemini")
            .join("antigravity-cli")
            .join("hooks.json"),
    ]
}

/// Read-only probe used by project-scope setup: checks only functional files
/// (`plugin.json` + `hooks.json`) and never aborts project setup on stale global
/// `README.md`/`logo.svg` or older global versions.
pub(super) fn probe_for_project(
    package: &Package,
    cwd: Option<&Path>,
) -> Result<ProjectGlobalProbe, String> {
    let Ok((home, _, plugins, plugin_dir, _)) = global_paths() else {
        return Ok(ProjectGlobalProbe { installed: false });
    };
    check_no_standalone_hooks(&standalone_global_hooks(&home))?;
    if !plugins.exists() && plugins.symlink_metadata().is_err() {
        return Ok(ProjectGlobalProbe { installed: false });
    }
    if !parents_real(&home, ".gemini/config/plugins/aigit-agent/hooks.json") {
        return Ok(ProjectGlobalProbe { installed: false });
    }
    let cli = platform::on_path(ID);
    let list = match cli.as_deref() {
        Some(program) => query_list(program, cwd.unwrap_or_else(|| Path::new(".")))?,
        None => ListEntry::Absent,
    };
    let installed = list == ListEntry::Enabled && package.global_ready_for_project(&plugin_dir);
    Ok(ProjectGlobalProbe { installed })
}

pub(super) fn execute(request: &Request, package: &Package) -> Result<Report, SetupError> {
    let cli = platform::on_path(ID).ok_or("找不到 agy CLI，请检查 PATH")?;
    let (home, config, plugins, plugin_dir, marker) = global_paths()?;
    if !parents_real(&home, ".gemini/config/plugins/aigit-agent/hooks.json") {
        return Err(SetupError::preflight(format!(
            "agy 全局插件目录含软链接或异常，保留 {}",
            plugin_dir.display()
        )));
    }
    if !request.removing() {
        check_no_standalone_hooks(&standalone_global_hooks(&home))?;
    }
    let cwd = request
        .dirs
        .first()
        .cloned()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let (state, changed) = reconcile(
        request,
        &cli,
        &config,
        &plugins,
        &plugin_dir,
        &marker,
        &cwd,
        package,
    )?;
    let installed = state.is_installed();
    if request.dirs.is_empty() && request.op == Op::Check && !installed {
        return Err(SetupError::preflight(
            "agy 尚未在用户全局接入，请运行 aigit setup --host agy",
        ));
    }
    let note = match state {
        GlobalState::Installed => "global",
        GlobalState::Outdated => "全局插件需更新",
        _ => "未接入",
    };
    let message = match state {
        GlobalState::Installed => "Antigravity 已全局接入".to_string(),
        GlobalState::Outdated => "Antigravity 全局插件需更新".to_string(),
        _ => "Antigravity 未全局接入".to_string(),
    };
    let items: Vec<_> = request
        .dirs
        .iter()
        .map(|dir| {
            json!({
                "dir": dir,
                "installed": installed,
                "changed": changed,
                "message": note,
            })
        })
        .collect();
    let affects = vec![plugin_dir.display().to_string()];
    Ok(Report {
        message,
        items,
        affects,
        notices: Vec::new(),
    })
}

fn lock_exists(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(meta) if meta.file_type().is_file() => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => Err(format!("agy 全局锁路径异常，请核对 {}", path.display())),
    }
}

fn read_lock(path: &Path) -> Result<File, String> {
    let err = |e| format!("无法读取 agy 全局锁 {}：{e}", path.display());
    let file = File::open(path).map_err(err)?;
    match file.try_lock_shared() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(BUSY.into()),
        Err(TryLockError::Error(e)) => return Err(err(e)),
    }
    if !platform::same_inode(&file, path).map_err(err)? {
        return Err("agy 全局锁已被替换，请重试".into());
    }
    Ok(file)
}

#[allow(clippy::too_many_arguments)]
fn reconcile(
    request: &Request,
    cli: &Path,
    config: &Path,
    plugins: &Path,
    plugin_dir: &Path,
    marker: &Path,
    cwd: &Path,
    package: &Package,
) -> Result<(GlobalState, bool), SetupError> {
    let lock_path = config.join(LOCK_NAME);
    let removing = request.removing();
    let inspect = || inspect_global(cli, plugins, plugin_dir, marker, cwd, package, removing);
    let will_change = |state: GlobalState| match request.op {
        Op::Check => false,
        Op::Plan | Op::Install => state != GlobalState::Installed,
        Op::RemovePlan | Op::Remove => state != GlobalState::Absent,
    };

    if !lock_exists(&lock_path)? {
        let initial = inspect();
        if !lock_exists(&lock_path)? {
            let state = initial?;
            let change = will_change(state);
            if !request.writes() || !change {
                return Ok((state, change));
            }
        }
    }
    if !request.writes() {
        let _guard = read_lock(&lock_path)?;
        let state = inspect()?;
        let change = will_change(state);
        return Ok((state, change));
    }
    let _guard = fsutil::try_lock_exclusive_checked_within(&lock_path, Duration::from_secs(2))
        .map_err(|e| format!("无法锁定 agy 全局配置：{e}"))?
        .ok_or(BUSY)?;
    let state = inspect()?;
    let change = will_change(state);
    if !change {
        return Ok((state, false));
    }
    let after = apply(
        cli, plugins, plugin_dir, marker, cwd, package, state, removing,
    )
    .map_err(SetupError::after_write)?;
    Ok((after, true))
}

fn inspect_global(
    cli: &Path,
    plugins: &Path,
    plugin_dir: &Path,
    marker: &Path,
    cwd: &Path,
    package: &Package,
    removing: bool,
) -> Result<GlobalState, String> {
    if !real_dir_exists(plugins)? {
        return Ok(GlobalState::Absent);
    }
    let bundle = package.inspect_global_dir(plugin_dir, marker)?;
    if let BundleState::Modified(why) = bundle {
        return Err(format!(
            "agy 全局插件入口不符、已修改或含额外文件，保留 {}（{why}）",
            plugin_dir.display()
        ));
    }
    let list = query_list(cli, cwd)?;
    let state = match (list, bundle) {
        (ListEntry::Enabled, BundleState::Current) => GlobalState::Installed,
        (ListEntry::Disabled, _) => GlobalState::Disabled,
        (ListEntry::Absent, BundleState::Absent) => GlobalState::Absent,
        (_, BundleState::Outdated) => GlobalState::Outdated,
        (ListEntry::Enabled, BundleState::Absent) => GlobalState::Partial {
            listed: true,
            on_disk: false,
        },
        (ListEntry::Absent, BundleState::Current) => GlobalState::Partial {
            listed: false,
            on_disk: true,
        },
        (_, BundleState::Modified(_)) => unreachable!(),
    };
    if !removing && state == GlobalState::Disabled {
        return Err("用户已停用 agy 全局插件，请先核对或运行 agy plugin enable aigit-agent".into());
    }
    Ok(state)
}

#[allow(clippy::too_many_arguments)]
fn apply(
    cli: &Path,
    plugins: &Path,
    plugin_dir: &Path,
    marker: &Path,
    cwd: &Path,
    package: &Package,
    state: GlobalState,
    removing: bool,
) -> Result<GlobalState, String> {
    if !removing {
        if matches!(
            state,
            GlobalState::Outdated
                | GlobalState::Partial {
                    listed: false,
                    on_disk: true
                }
        ) {
            package.remove_managed_dir(plugin_dir, marker)?;
        }
        let staged = package.stage_temp()?;
        let pkg = staged.path().to_string_lossy().into_owned();
        let out = run_host_cmd(cli, cwd, &["plugin", "install", &pkg])?;
        if !out.success {
            return Err(format_host_failure("agy", "plugin install", &out));
        }
        package.write_global_marker(marker)?;
        let after = inspect_global(cli, plugins, plugin_dir, marker, cwd, package, false)?;
        if after != GlobalState::Installed {
            return Err(format!(
                "agy plugin install 执行后状态或内容不符，请核对 {} 后重试",
                plugin_dir.display()
            ));
        }
        return Ok(after);
    }

    let should_uninstall = matches!(
        state,
        GlobalState::Installed
            | GlobalState::Outdated
            | GlobalState::Disabled
            | GlobalState::Partial { listed: true, .. }
    );
    if should_uninstall {
        let out = run_host_cmd(cli, cwd, &["plugin", "uninstall", PLUGIN_NAME])?;
        if !out.success {
            return Err(format_host_failure("agy", "plugin uninstall", &out));
        }
    }
    let after = inspect_global(cli, plugins, plugin_dir, marker, cwd, package, true)?;
    if matches!(
        after,
        GlobalState::Outdated
            | GlobalState::Partial {
                listed: false,
                on_disk: true
            }
    ) {
        package.remove_managed_dir(plugin_dir, marker)?;
        let final_state = inspect_global(cli, plugins, plugin_dir, marker, cwd, package, true)?;
        if final_state != GlobalState::Absent {
            return Err(format!(
                "agy plugin uninstall 执行后仍未清理干净，请核对 {} 后重试",
                plugin_dir.display()
            ));
        }
        return Ok(final_state);
    }
    if after != GlobalState::Absent {
        return Err(format!(
            "agy plugin uninstall 执行后仍处于接入状态，请核对 {} 后重试",
            plugin_dir.display()
        ));
    }
    remove_marker(marker);
    Ok(after)
}

fn query_list(cli: &Path, cwd: &Path) -> Result<ListEntry, String> {
    let out = run_host_cmd(cli, cwd, &["plugin", "list", "--json"])?;
    if !out.success {
        return Err(format_host_failure("agy", "plugin list --json", &out));
    }
    let parsed: Value = serde_json::from_str(out.stdout.trim())
        .map_err(|e| format!("看不懂 agy plugin list --json 输出：{e}"))?;
    let items = parsed
        .as_array()
        .or_else(|| parsed.get("plugins").and_then(Value::as_array))
        .ok_or("agy plugin list --json 输出格式不是列表")?;
    for item in items {
        if item["name"].as_str() == Some(PLUGIN_NAME) {
            let enabled = item["enabled"].as_bool().unwrap_or(true);
            return Ok(if enabled {
                ListEntry::Enabled
            } else {
                ListEntry::Disabled
            });
        }
    }
    Ok(ListEntry::Absent)
}
