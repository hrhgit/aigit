mod market;
mod native;

use super::{Claude, ID};
use aigit_host_kit::{
    contract::{CONTRACT_VERSION, Host},
    frame,
};
use aigit_plugin_kit::{fsutil, git::Git, owned::parents_real, platform};
use aigit_setup::hosts::claude::{PROJECT_SETTINGS, claude_config_dir, market_dir};
use aigit_setup::{exclude, hosts::HostInspection, owned};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::{self, BufRead},
    path::{Path, PathBuf},
};

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Op {
    Plan,
    Install,
    Check,
    RemovePlan,
    Remove,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Project,
    Global,
}

#[derive(Deserialize)]
struct Request {
    version: u32,
    id: String,
    program: String,
    dirs: Vec<PathBuf>,
    op: Op,
    scope: Scope,
}

pub fn run() -> Result<i32, String> {
    let response = read_request().and_then(|request| request.execute());
    let code = i32::from(response.is_err());
    let value = response.unwrap_or_else(|message| {
        json!({
            "version":CONTRACT_VERSION, "id":ID, "ok":false, "message":message, "items":[]
        })
    });
    frame::send(&mut io::stdout().lock(), &value)?;
    Ok(code)
}

fn read_request() -> Result<Request, String> {
    let mut input = io::stdin().lock();
    let request: Request = frame::read_line(&mut input, "读取 Claude setup 请求")?;
    if !input.fill_buf().map_err(|err| err.to_string())?.is_empty() {
        return Err("setup 只接受一行请求".into());
    }
    if request.version != CONTRACT_VERSION || request.id != ID {
        return Err("Claude setup 请求的宿主名或版本不匹配".into());
    }
    let program = platform::invoked_exe().map_err(|err| err.to_string())?;
    if program.to_str() != Some(&request.program) || !program.is_absolute() {
        return Err("program 必须是调用本宿主的绝对路径".into());
    }
    let cwd = std::env::current_dir().map_err(|err| err.to_string())?;
    let repo = aigit_plugin_kit::git::discover_dirs(&cwd, false).map_err(|err| err.message)?;
    let mut seen = HashSet::new();
    for dir in &request.dirs {
        let target = aigit_plugin_kit::git::discover_dirs(dir, false).map_err(|err| err.message)?;
        if !fsutil::same_dir(&repo.common_dir, &target.common_dir)
            || !target
                .worktree
                .is_some_and(|root| fsutil::same_dir(&root, dir))
        {
            return Err(format!("目录不属于当前仓库的工作树根：{}", dir.display()));
        }
        if !dir.is_absolute() || !dir.is_dir() || !seen.insert(fsutil::dir_key(dir)) {
            return Err(format!(
                "目录必须存在、为绝对路径且不重复：{}",
                dir.display()
            ));
        }
    }
    Ok(request)
}

impl Request {
    fn global(&self) -> bool {
        matches!(self.scope, Scope::Global)
    }
    fn removing(&self) -> bool {
        matches!(self.op, Op::Remove | Op::RemovePlan)
    }
    fn installed(&self, state: &HostInspection) -> bool {
        if self.removing() && !self.global() {
            state.project_installed
        } else {
            state.is_ready(self.global())
        }
    }

    fn inspect(
        &self,
        cli: &Path,
        dirs: &[PathBuf],
        config: &Path,
        package: &Path,
        hooks: &Value,
    ) -> Result<Vec<HostInspection>, String> {
        let global = self.global();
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
                    && (protection.block_removal || !self.removing() && self.op != Op::Check)
                {
                    return Err(format!(
                        "{}：{}。{}",
                        dir.display(),
                        protection.problem,
                        protection.hint
                    ));
                }
                if global && !self.removing() && state.global_disabled {
                    return Err("用户已停用 Claude 插件，请先核对全局设置".into());
                }
                Ok(state)
            })
            .collect()
    }

    fn execute(&self) -> Result<Value, String> {
        let cli =
            aigit_setup::platform::find_program(ID).ok_or("找不到 Claude CLI，请检查 PATH")?;
        let config = claude_config_dir()
            .filter(|path| path.is_absolute())
            .ok_or("无法确定 Claude 配置目录")?;
        let package = market_dir().ok_or("无法确定 Claude 市场目录")?;
        let hooks = market::hooks(&self.program)?;
        let global = self.global();
        let remove = self.removing();
        let write = matches!(self.op, Op::Install | Op::Remove);
        let cwd = std::env::current_dir().map_err(|err| err.to_string())?;
        let dirs = if global {
            std::slice::from_ref(&cwd)
        } else {
            &self.dirs[..]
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
        let inspect = || self.inspect(&cli, dirs, &config, &package, &hooks);
        let before = inspect()?;
        if !has_market
            && before.iter().any(|state| {
                state.project_installed || state.local_installed || state.global_installed
            })
        {
            return Err(
                "已有 Claude 接入但无法确认市场入口，请核对缓存，更新插件并重启 Claude".into(),
            );
        }
        if self.dirs.is_empty()
            && self.op == Op::Check
            && !before.iter().any(|state| self.installed(state))
        {
            return Err("Claude 尚未接入".into());
        }
        let mut changed: Vec<_> = before
            .iter()
            .map(|state| self.op != Op::Check && self.installed(state) == remove)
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
            self.apply(dirs, &cli, &package, &changed)?;
            if ignored || project && remove && adjust_ignore(&dirs[0], false, &mut message)? {
                changed[0] = true;
            }
            if needs_install || remove && changed.iter().any(|item| *item) {
                inspect()?
            } else {
                before
            }
        } else {
            before
        };
        if write && after.iter().any(|state| self.installed(state) == remove) {
            return Err("Claude 执行后状态不符，请检查 plugin list 和配置后重试".into());
        }
        let items: Vec<_> = self.dirs.iter().enumerate().map(|(index, dir)| {
            let slot = if global { 0 } else { index };
            let state = &after[slot];
            let note = state.protected(global).map(|guard| guard.problem).or_else(|| state.active_scope(global)).unwrap_or("未接入");
            json!({"dir":dir, "installed":self.installed(state), "changed":changed[slot], "message":note})
        }).collect();
        Ok(
            json!({"version":CONTRACT_VERSION, "id":ID, "ok":true, "message":message, "items":items,
            "scopes":["project","global"], "wake":Claude.wake_capabilities(), "affects":affects}),
        )
    }

    fn apply(
        &self,
        dirs: &[PathBuf],
        cli: &Path,
        package: &Path,
        changed: &[bool],
    ) -> Result<(), String> {
        for (dir, change) in dirs.iter().zip(changed) {
            if !self.global() {
                owned::refresh(dir).map_err(|err| err.message)?;
            }
            if !change {
                continue;
            }
            let result = if self.removing() {
                native::remove(cli, dir, self.global())
            } else {
                native::install(cli, package, dir, self.global())
            };
            result.map_err(|err| format!("{}：{}", dir.display(), err.message))?;
        }
        Ok(())
    }
}

fn adjust_ignore(dir: &Path, enable: bool, message: &mut String) -> Result<bool, String> {
    let git = Git::discover(dir, false).map_err(|err| err.message)?;
    let mut roots = exclude::current_roots(&git).map_err(|err| err.message)?;
    roots.retain(|root| root != PROJECT_SETTINGS);
    if enable {
        roots.push(PROJECT_SETTINGS.into());
    }
    let (changed, plan) = exclude::apply(&git, Some(dir), &roots).map_err(|err| err.message)?;
    if let Some(note) = plan.note() {
        *message = note;
    }
    Ok(changed)
}
