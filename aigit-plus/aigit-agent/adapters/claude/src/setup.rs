mod config;
mod market;
mod native;
mod windows;

use super::{Claude, ID};
use aigit_host_kit::setup::{
    self, BundleState, Op, Report, Request, Scope, SetupError, revoke_owned, update_exclude_root,
};
use aigit_plugin_kit::{fsutil, owned::parents_real, platform};
use config::{PROJECT_SETTINGS, claude_config_dir, market_dir, market_marker};
use market::CacheState;
use native::HostInspection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub fn run() -> Result<i32, String> {
    setup::run(&Claude, "Claude", &[Scope::Project, Scope::Global], execute)
}

fn installed(request: &Request, state: &HostInspection) -> bool {
    if request.removing() && !request.global() {
        state.project_installed
    } else if request.removing() {
        state.global_installed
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
    market_outdated: bool,
) -> Result<Vec<HostInspection>, String> {
    let global = request.global();
    let remove = request.removing();
    let index_cache = market::inspect_cache(config, hooks)?;
    if !remove && let CacheState::Conflict(err) = index_cache {
        return Err(err);
    }
    let scan = native::ClaudeGlobal::probe(
        cli.into(),
        Some(package.into()),
        dirs,
        dirs.first().map(PathBuf::as_path),
    );
    let list_cache = scan.inspect_cache(hooks);
    if !remove && let CacheState::Conflict(err) = list_cache {
        return Err(err);
    }
    let outdated = !remove
        && (market_outdated
            || matches!(index_cache, CacheState::Stale)
            || matches!(list_cache, CacheState::Stale));
    let mut states = Vec::with_capacity(dirs.len());
    let mut first_block: Option<String> = None;
    for dir in dirs {
        let state = scan.inspect_dir((!global).then_some(dir), outdated);
        if let Some(protection) = state.protected(global)
            && (protection.block_removal || !remove && request.op != Op::Check)
        {
            if request.writes() && !global && protection.block_removal {
                let _ = revoke_owned(dir, &[PROJECT_SETTINGS]);
            }
            if first_block.is_none() {
                first_block = Some(format!(
                    "{}：{}。{}",
                    dir.display(),
                    protection.problem,
                    protection.hint
                ));
            }
            continue;
        }
        if first_block.is_none() && global && !remove && state.global_disabled {
            first_block = Some("用户已停用 Claude 插件，请先核对全局设置".into());
            continue;
        }
        states.push(state);
    }
    if let Some(err) = first_block {
        return Err(err);
    }
    Ok(states)
}

fn execute(request: &Request) -> Result<Report, SetupError> {
    let cli = platform::on_path(ID).ok_or("找不到 Claude CLI，请检查 PATH")?;
    let config = claude_config_dir()
        .filter(|path| path.is_absolute())
        .ok_or("无法确定 Claude 配置目录")?;
    let package = market_dir().ok_or("无法确定 Claude 市场目录")?;
    let marker = market_marker().ok_or("无法确定 Claude 市场标记路径")?;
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
        return Err(SetupError::preflight(format!(
            "保留含链接或异常的配置目录 {}",
            config.display()
        )));
    }
    if !global && let Some(dir) = dirs.iter().find(|dir| !parents_real(dir, PROJECT_SETTINGS)) {
        return Err(SetupError::preflight(format!(
            "保留含链接的配置目录 {}",
            dir.display()
        )));
    }
    let _guard = if write {
        Some(
            fsutil::lock_exclusive_checked(&config.join("aigit-marketplace.lock"))
                .map_err(|err| err.to_string())?,
        )
    } else {
        None
    };
    let market_state = market::inspect(&package, &marker, &hooks)?;
    if let BundleState::Modified(why) = &market_state {
        return Err(SetupError::preflight(format!(
            "市场入口过期或已修改，保留 {}（{why}），请核对登记、更新插件并重启 Claude",
            package.display()
        )));
    }
    let market_outdated = market_state == BundleState::Outdated;
    let has_market = matches!(market_state, BundleState::Current | BundleState::Outdated);
    let inspect_dirs = |outdated| inspect(request, &cli, dirs, &config, &package, &hooks, outdated);
    let before = inspect_dirs(market_outdated)?;
    if !has_market
        && before
            .iter()
            .any(|state| state.project_installed || state.local_installed || state.global_installed)
    {
        return Err(SetupError::preflight(
            "已有 Claude 接入但无法确认市场入口，请核对缓存，更新插件并重启 Claude",
        ));
    }
    if request.dirs.is_empty()
        && request.op == Op::Check
        && !before.iter().any(|state| installed(request, state))
    {
        return Err(SetupError::preflight("Claude 尚未接入"));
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
        apply_and_verify(
            request,
            dirs,
            &cli,
            &package,
            &marker,
            &hooks,
            &market_state,
            before,
            &mut changed,
            &mut message,
            &inspect_dirs,
        )
        .map_err(SetupError::after_write)?
    } else {
        before
    };
    Ok(Report {
        message,
        items: report_items(request, &after, &changed),
        affects,
        notices: if request.op == Op::Check {
            windows::notice(&cwd).into_iter().collect()
        } else {
            Vec::new()
        },
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_and_verify(
    request: &Request,
    dirs: &[PathBuf],
    cli: &Path,
    package: &Path,
    marker: &Path,
    hooks: &Value,
    market_state: &BundleState,
    before: Vec<HostInspection>,
    changed: &mut [bool],
    message: &mut String,
    inspect_dirs: &impl Fn(bool) -> Result<Vec<HostInspection>, String>,
) -> Result<Vec<HostInspection>, String> {
    let global = request.global();
    let remove = request.removing();
    let needs_install = !remove && changed.iter().any(|item| *item);
    if needs_install && *market_state != BundleState::Current {
        market::sync(package, marker, hooks)?;
    }
    let project = !global && !dirs.is_empty();
    let protect =
        project && !remove && (needs_install || before.iter().any(|state| state.project_installed));
    let ignored = protect && adjust_ignore(&dirs[0], true, message)?;
    apply(request, dirs, cli, package, changed)?;
    if ignored || project && remove && adjust_ignore(&dirs[0], false, message)? {
        changed[0] = true;
    }
    let after = if needs_install || remove && changed.iter().any(|item| *item) {
        inspect_dirs(false)?
    } else {
        before
    };
    if after
        .iter()
        .any(|state| installed(request, state) == remove)
    {
        return Err("Claude 执行后状态不符，请检查 plugin list 和配置后重试".into());
    }
    Ok(after)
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
                .or_else(|| state.project_outdated.then_some("市场入口或缓存需更新"))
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
        if !change {
            continue;
        }
        let result = if request.removing() {
            native::remove(cli, dir, request.global())
        } else {
            native::install(cli, package, dir, request.global())
        };
        result.map_err(|err| format!("{}：{err}", dir.display()))?;
    }
    Ok(())
}

fn adjust_ignore(dir: &Path, enable: bool, message: &mut String) -> Result<bool, String> {
    let (changed, note) = update_exclude_root(dir, PROJECT_SETTINGS, enable)?;
    if let Some(note) = note {
        *message = note;
    }
    Ok(changed)
}
