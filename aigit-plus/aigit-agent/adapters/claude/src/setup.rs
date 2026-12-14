mod market;
mod native;

use super::{Claude, ID};
use aigit_host_kit::setup::{self, Op, Report, Request, Scope};
use aigit_plugin_kit::{fsutil, git::Git, owned::parents_real};
use aigit_setup::hosts::claude::{PROJECT_SETTINGS, claude_config_dir, market_dir};
use aigit_setup::{exclude, hosts::HostInspection, owned};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub fn run() -> Result<i32, String> {
    setup::run(&Claude, "Claude", &[Scope::Project, Scope::Global], execute)
}

fn installed(request: &Request, state: &HostInspection) -> bool {
    if request.removing() && !request.global() {
        state.project_installed
    } else {
        state.is_ready(request.global())
    }
}

fn inspect(
    request: &Request,
    cli: &Path,
    dirs: &[PathBuf],
    config: &Path,
    package: &Path,
    hooks: &Value,
) -> Result<Vec<HostInspection>, String> {
    let global = request.global();
    market::verify_cache(config, hooks)?;
    let scan = native::ClaudeGlobal::probe(
        cli.into(),
        Some(package.into()),
        dirs,
        dirs.first().map(PathBuf::as_path),
    );
    scan.verify_cache(hooks)?;
    dirs.iter()
        .map(|dir| {
            let state = scan.inspect_dir((!global).then_some(dir));
            if let Some(protection) = state.protected(global)
                && (protection.block_removal || !request.removing() && request.op != Op::Check)
            {
                return Err(format!(
                    "{}：{}。{}",
                    dir.display(),
                    protection.problem,
                    protection.hint
                ));
            }
            if global && !request.removing() && state.global_disabled {
                return Err("用户已停用 Claude 插件，请先核对全局设置".into());
            }
            Ok(state)
        })
        .collect()
}

fn execute(request: &Request) -> Result<Report, String> {
    let cli = aigit_setup::platform::find_program(ID).ok_or("找不到 Claude CLI，请检查 PATH")?;
    let config = claude_config_dir()
        .filter(|path| path.is_absolute())
        .ok_or("无法确定 Claude 配置目录")?;
    let package = market_dir().ok_or("无法确定 Claude 市场目录")?;
    let hooks = market::hooks(&request.program)?;
    let global = request.global();
    let remove = request.removing();
    let write = request.writes();
    let cwd = std::env::current_dir().map_err(|err| err.to_string())?;
    let dirs = if global {
        std::slice::from_ref(&cwd)
    } else {
        &request.dirs[..]
    };
    if config.symlink_metadata().is_ok_and(|meta| !meta.is_dir())
        || !parents_real(&config, "plugins/installed_plugins.json")
    {
        return Err(format!("保留含链接或异常的配置目录 {}", config.display()));
    }
    if !global && let Some(dir) = dirs.iter().find(|dir| !parents_real(dir, PROJECT_SETTINGS)) {
        return Err(format!("保留含链接的配置目录 {}", dir.display()));
    }
    let _guard = if write {
        Some(
            fsutil::lock_exclusive_checked(&config.join("aigit-marketplace.lock"))
                .map_err(|err| err.to_string())?,
        )
    } else {
        None
    };
    let has_market = market::ensure(&package, &hooks, false)?;
    let inspect_dirs = || inspect(request, &cli, dirs, &config, &package, &hooks);
    let before = inspect_dirs()?;
    if !has_market
        && before
            .iter()
            .any(|state| state.project_installed || state.local_installed || state.global_installed)
    {
        return Err("已有 Claude 接入但无法确认市场入口，请核对缓存，更新插件并重启 Claude".into());
    }
    if request.dirs.is_empty()
        && request.op == Op::Check
        && !before.iter().any(|state| installed(request, state))
    {
        return Err("Claude 尚未接入".into());
    }
    let mut changed: Vec<_> = before
        .iter()
        .map(|state| request.op != Op::Check && installed(request, state) == remove)
        .collect();
    let mut affects = vec![package.display().to_string()];
    for state in &before {
        affects.extend(state.affects(global));
    }
    let mut message = String::from("Claude Code");
    let after = if write {
        let needs_install = !remove && changed.iter().any(|item| *item);
        if needs_install {
            market::ensure(&package, &hooks, true)?;
        }
        let project = !global && !dirs.is_empty();
        let protect = project
            && !remove
            && (needs_install || before.iter().any(|state| state.project_installed));
        let ignored = protect && adjust_ignore(&dirs[0], true, &mut message)?;
        apply(request, dirs, &cli, &package, &changed)?;
        if ignored || project && remove && adjust_ignore(&dirs[0], false, &mut message)? {
            changed[0] = true;
        }
        if needs_install || remove && changed.iter().any(|item| *item) {
            inspect_dirs()?
        } else {
            before
        }
    } else {
        before
    };
    if write
        && after
            .iter()
            .any(|state| installed(request, state) == remove)
    {
        return Err("Claude 执行后状态不符，请检查 plugin list 和配置后重试".into());
    }
    Ok(Report {
        message,
        items: report_items(request, &after, &changed),
        affects,
        notices: Vec::new(),
    })
}

fn report_items(request: &Request, after: &[HostInspection], changed: &[bool]) -> Vec<Value> {
    let global = request.global();
    request
        .dirs
        .iter()
        .enumerate()
        .map(|(index, dir)| {
            let slot = if global { 0 } else { index };
            let state = &after[slot];
            let note = state
                .protected(global)
                .map(|guard| guard.problem)
                .or_else(|| state.active_scope(global))
                .unwrap_or("未接入");
            json!({
                "dir": dir, "installed": installed(request, state),
                "changed": changed[slot], "message": note
            })
        })
        .collect()
}

fn apply(
    request: &Request,
    dirs: &[PathBuf],
    cli: &Path,
    package: &Path,
    changed: &[bool],
) -> Result<(), String> {
    for (dir, change) in dirs.iter().zip(changed) {
        if !request.global() {
            owned::refresh(dir).map_err(|err| err.message)?;
        }
        if !change {
            continue;
        }
        let result = if request.removing() {
            native::remove(cli, dir, request.global())
        } else {
            native::install(cli, package, dir, request.global())
        };
        result.map_err(|err| format!("{}：{}", dir.display(), err.message))?;
    }
    Ok(())
}

fn adjust_ignore(dir: &Path, enable: bool, message: &mut String) -> Result<bool, String> {
    let git = Git::discover(dir, false).map_err(|err| err.message)?;
    let (changed, plan) = exclude::apply_with_roots(&git, Some(dir), |mut roots| {
        roots.retain(|root| root != PROJECT_SETTINGS);
        if enable {
            roots.push(PROJECT_SETTINGS.into());
        }
        roots
    })
    .map_err(|err| err.message)?;
    if let Some(note) = plan.note() {
        *message = note;
    }
    Ok(changed)
}
