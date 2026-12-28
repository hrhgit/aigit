//! 显式 `.program` 固定入口。没有固定入口时，比较当前自动登记与本次安装目标。
//! 目标按 `aigit.pluginPath`、当前独立包、同级安装目录、`PATH` 排序。

use crate::config::Plugin;
use crate::installed::{self, InstalledPlugin, PackageVersion};
use crate::{Result, platform};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::git::Git;
use std::path::{Path, PathBuf};

/// 实际分派与安装目标之间的差异。显式路径只查是否有效，不推断它的来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ProgramState {
    /// 已对齐目标程序（含软链指向同一文件），或尚未写入且 `aigit` 查找结果就是目标。
    Aligned,
    /// 没有显式路径或自动登记，但 `aigit` 按 `pluginPath`/`PATH` 分派的结果与当前安装不同。
    UnrecordedMismatch {
        dispatched: Option<PathBuf>,
        target: PathBuf,
    },
    /// 自动登记与本次安装的目标不同。
    StaleManaged { recorded: PathBuf, target: PathBuf },
    /// 自动登记的路径已经失效。
    StaleMissing { recorded: PathBuf },
    /// 用户指定了有效的程序路径。
    Pinned,
    /// 用户自定义命令或仓库外配置指向已不存在的文件，拒绝静默覆盖。
    BrokenCustom { recorded: PathBuf, is_local: bool },
}

/// 单个受管插件（含 `setup` 与 `multi`）的程序解析与登记诊断结果。
#[derive(Debug, Clone)]
pub struct ProgramResolution {
    pub name: String,
    pub program: String,
    pub(super) target: Option<PathBuf>,
    package: Option<InstalledPlugin>,
    /// `aigit` 当前实际会分派到的程序路径；若登记路径指向不存在的文件则为 `None`。
    pub effective: Option<PathBuf>,
    pub(super) state: ProgramState,
}

impl ProgramResolution {
    pub(super) fn package_bin(&self) -> Option<&Path> {
        self.package.as_ref()?.bin_dir()
    }

    pub(crate) fn effective_package_version(&self) -> Option<PackageVersion> {
        let package = self.package.as_ref()?;
        let effective = self.effective.as_deref()?;
        platform::same_path(effective, &package.executable).then(|| package.release.clone())
    }

    /// 当前是否能定位到可执行的程序（用于判断 `setup` 步骤是否被缺失程序阻塞）。
    pub fn can_run(&self) -> bool {
        match &self.state {
            ProgramState::BrokenCustom { .. } => false,
            _ => self.target.is_some() || self.effective.is_some(),
        }
    }

    /// 登记是否需要刷新到当前目标程序。
    pub fn needs_refresh(&self) -> bool {
        self.target.is_some()
            && matches!(
                self.state,
                ProgramState::StaleManaged { .. }
                    | ProgramState::StaleMissing { .. }
                    | ProgramState::UnrecordedMismatch { .. }
            )
    }

    /// 是否因用户自定义/仓库外 `.program` 失效而阻塞（绝不静默覆盖）。
    pub fn is_blocked_custom(&self) -> bool {
        matches!(self.state, ProgramState::BrokenCustom { .. })
    }

    /// 是否属于 `--repair` 可安全恢复的“失效本地标准名 `.program` 登记”。
    pub fn is_repairable_broken_local(&self) -> bool {
        matches!(
            &self.state,
            ProgramState::BrokenCustom { recorded, is_local: true }
                if is_standard_filename(recorded, &self.program)
        ) && self.target.is_some()
    }

    /// 在 `--repair` 模式下清理失效的本地 `aigit.<name>.program`，以便重新登记当前目标程序。
    pub fn clear_repairable_local(&self, git: Option<&Git>) -> Result<bool> {
        if !self.is_repairable_broken_local() {
            return Ok(false);
        }
        let Some(git) = git else {
            return Ok(false);
        };
        git.unset_local_config(&format!("aigit.{}.program", self.name))
    }

    /// 程序绑定本身是否健康（不含各钩子点是否齐备的检查）。
    pub fn is_healthy_binding(&self) -> bool {
        matches!(self.state, ProgramState::Aligned | ProgramState::Pinned) && self.can_run()
    }

    /// 针对不健康或需刷新的绑定给出原因和修复提示。
    pub fn problem_and_hint(&self) -> Option<(String, String)> {
        let key = if self.is_blocked_custom() {
            format!("aigit.{}.program", self.name)
        } else {
            format!("aigit.{}.registered", self.name)
        };
        match &self.state {
            ProgramState::StaleManaged { recorded, target } => Some((
                format!(
                    "配置 {key} 仍指向旧程序（{}），与当前安装（{}）不一致",
                    recorded.display(),
                    target.display()
                ),
                self.refresh_hint(Some(target)),
            )),
            ProgramState::StaleMissing { recorded } => {
                if let Some(target) = &self.target {
                    Some((
                        format!(
                            "配置 {key} 指向的程序已不存在（{}），需要重跑 setup 更新路径",
                            recorded.display()
                        ),
                        self.refresh_hint(Some(target)),
                    ))
                } else {
                    Some((
                        format!("登记的程序路径已不存在：{}", recorded.display()),
                        self.missing_hint(),
                    ))
                }
            }
            ProgramState::UnrecordedMismatch { dispatched, target } => {
                let msg = match dispatched {
                    Some(d) => format!(
                        "未记录 {key}，aigit 将分派到 {}，与当前安装（{}）不一致",
                        d.display(),
                        target.display()
                    ),
                    None => format!(
                        "未记录 {key}，且 PATH 上找不到 {}（当前安装位于 {}）",
                        self.program,
                        target.display()
                    ),
                };
                Some((msg, self.refresh_hint(Some(target))))
            }
            ProgramState::BrokenCustom {
                recorded,
                is_local: true,
            } => {
                let repair_hint = if is_standard_filename(recorded, &self.program) {
                    format!(
                        "运行 aigit setup --repair，或修复 {} / 运行 git config --local --unset {key} 后重跑 aigit setup",
                        recorded.display()
                    )
                } else {
                    format!(
                        "修复 {}，或运行 git config --local --unset {key} 后重跑 aigit setup",
                        recorded.display()
                    )
                };
                Some((
                    format!(
                        "自定义配置 {key} 指向的程序已不存在：{}",
                        recorded.display()
                    ),
                    repair_hint,
                ))
            }
            ProgramState::BrokenCustom {
                recorded,
                is_local: false,
            } => Some((
                format!(
                    "仓库外配置 {key} 指向的程序已不存在：{}",
                    recorded.display()
                ),
                format!("用 git config --show-origin {key} 查来源并修复或移除该配置"),
            )),
            ProgramState::Aligned if !self.can_run() => Some((
                format!("PATH 上找不到程序 {}", self.program),
                self.missing_hint(),
            )),
            ProgramState::Aligned | ProgramState::Pinned => None,
        }
    }

    /// 计划或预演刷新 `.registered` 时的步骤附注。
    pub fn refresh_note(&self) -> Option<String> {
        let key = format!("aigit.{}.registered", self.name);
        match &self.state {
            ProgramState::StaleManaged { recorded, .. } => Some(format!(
                "配置 {key} 指向旧程序（{}），将更新到当前安装路径",
                recorded.display()
            )),
            ProgramState::StaleMissing { recorded } => Some(format!(
                "配置 {key} 指向的程序已不存在（{}），将更新到当前安装路径",
                recorded.display()
            )),
            ProgramState::UnrecordedMismatch { .. } => Some(format!("将当前安装路径写入 {key}")),
            _ => None,
        }
    }

    fn refresh_hint(&self, target: Option<&Path>) -> String {
        if self.name == crate::NAME {
            if let Some(t) = target {
                return format!("运行 {} 更新登记的程序路径", t.display());
            }
            return "运行当前版本的 aigit-setup 更新登记的程序路径".into();
        }
        if self.name == "multi" {
            return "运行 aigit setup --remote <远端> 更新登记的程序路径".into();
        }
        "运行当前版本的 aigit-setup（或 aigit setup）更新登记的程序路径".into()
    }

    fn missing_hint(&self) -> String {
        if self.name == "multi" {
            return crate::multi::MULTI_MISSING_HINT.into();
        }
        "确认已完整安装 aigit-plus 并且其 bin 目录在 PATH 里".into()
    }
}

/// 当前正在运行的 `aigit-setup` 路径（保留 `current/bin` 软链/联接，剥离 Windows `\\?\`）。
pub fn self_exe() -> Option<PathBuf> {
    let exe = aigit_plugin_kit::platform::invoked_exe()
        .or_else(|_| std::env::current_exe())
        .ok()?;
    Some(platform::strip_verbatim(exe))
}

/// 这个包里的两个程序：`aigit-setup` 和 `aigit-settings`。
fn is_ours(exe: &Path) -> bool {
    [crate::PROGRAM, crate::settings::PROGRAM]
        .iter()
        .any(|name| is_standard_filename(exe, name))
}

/// 若当前可执行文件名本身就是这个包的程序，返回其所在目录（“本安装目录”）。
pub fn self_bin_dir() -> Option<PathBuf> {
    let exe = self_exe()?;
    is_ours(&exe)
        .then(|| exe.parent().map(Path::to_path_buf))
        .flatten()
}

/// 检查当前 `aigit` 主程序是否可运行（`PATH`、`AIGIT_EXE` 或本安装目录同级 `aigit`）。
/// 若 `self_bin_dir()` 与 `AIGIT_EXE` 指向同一物理目录（例如 `current -> install-v1` 稳定软链），
/// 返回保留软链的同级 `aigit` 路径，使 `post-commit` 与跨版本升级保持零变动。
pub fn find_runnable_aigit() -> Option<PathBuf> {
    let exe = aigit::exe();
    let path = PathBuf::from(&exe);
    let found = if path.components().count() > 1 {
        path.is_file().then_some(path)
    } else {
        platform::find_program(exe.to_str()?)
    }?;
    if let Some(dir) = self_bin_dir()
        && let Some(parent) = found.parent()
        && platform::same_path(&dir, parent)
        && let Some(sib) = aigit_plugin_kit::platform::find_in_dir(&dir, "aigit")
        && platform::same_path(&sib, &found)
    {
        return Some(sib);
    }
    Some(found)
}

/// 解析受管插件的目标程序与 `.git/config` 登记状态。
pub fn resolve(git: Option<&Git>, name: &str) -> Result<ProgramResolution> {
    resolve_at(git, name, None)
}

pub fn resolve_at(
    git: Option<&Git>,
    name: &str,
    start: Option<&Path>,
) -> Result<ProgramResolution> {
    let own_exe = self_exe();
    let own_dir = own_exe
        .as_deref()
        .filter(|e| is_ours(e))
        .and_then(Path::parent);
    resolve_with_at(git, name, own_dir, own_exe.as_deref(), start)
}

/// 供 `ext_hosts` 定位 `aigit-agent`：保留合法自定义覆盖，否则优先显式 `pluginPath`、本安装目录、`PATH`。
pub fn resolve_agent_for_extra_hosts(git: Option<&Git>, cwd: &Path) -> Result<PathBuf> {
    Ok(resolve_at(git, Plugin::Agent.as_str(), Some(cwd))?
        .selected()?
        .to_path_buf())
}

#[cfg(test)]
pub(crate) fn resolve_with(
    git: Option<&Git>,
    name: &str,
    own_bin_dir: Option<&Path>,
    own_exe: Option<&Path>,
) -> Result<ProgramResolution> {
    resolve_with_at(git, name, own_bin_dir, own_exe, None)
}

fn resolve_with_at(
    git: Option<&Git>,
    name: &str,
    own_bin_dir: Option<&Path>,
    own_exe: Option<&Path>,
    start: Option<&Path>,
) -> Result<ProgramResolution> {
    let program = format!("aigit-{name}");
    let plugin_paths = git.map(aigit::plugin_paths).unwrap_or_default();
    let override_path = plugin_paths
        .iter()
        .find_map(|dir| aigit_plugin_kit::platform::find_in_dir(dir, &program));
    let key = format!("aigit.{name}.program");
    let pinned = git
        .map(|git| git.config(&key))
        .transpose()?
        .flatten()
        .filter(|path| !path.trim().is_empty());
    let independent = if override_path.is_none()
        && pinned
            .as_ref()
            .is_none_or(|path| !Path::new(path.trim()).is_file())
    {
        installed::installed_plugin_at(name, start)?
    } else {
        None
    };
    let target = override_path
        .or_else(|| independent.as_ref().map(|plugin| plugin.executable.clone()))
        .or_else(|| find_bundled_target(own_bin_dir, own_exe, name, &program));
    let package = if pinned.is_none() { independent } else { None };
    if let Some(plugin) = &package {
        plugin.check_interfaces()?;
    }

    let Some(git) = git else {
        let effective = target.clone();
        return Ok(ProgramResolution {
            name: name.to_string(),
            program,
            target,
            package,
            effective,
            state: ProgramState::Aligned,
        });
    };

    let explicit = pinned.is_some();
    let registered = match &pinned {
        Some(pin) => Some(pin.clone()),
        None => git
            .config(&format!("aigit.{name}.registered"))?
            .filter(|v| !v.trim().is_empty()),
    };
    let Some(recorded_raw) = registered else {
        let dispatched = aigit::find_plugin_in_dirs(&plugin_paths, name);
        let state = match &target {
            Some(t)
                if !dispatched
                    .as_ref()
                    .is_some_and(|d| platform::same_path(d, t)) =>
            {
                ProgramState::UnrecordedMismatch {
                    dispatched: dispatched.clone(),
                    target: t.clone(),
                }
            }
            _ => ProgramState::Aligned,
        };
        return Ok(ProgramResolution {
            name: name.to_string(),
            program,
            target,
            package,
            effective: dispatched,
            state,
        });
    };

    let recorded = PathBuf::from(recorded_raw.trim());
    let exists = recorded.is_file();
    let effective = exists.then(|| recorded.clone());
    let state = if explicit {
        if exists {
            ProgramState::Pinned
        } else {
            ProgramState::BrokenCustom {
                recorded,
                is_local: git.config_local(&key)? == pinned,
            }
        }
    } else if !exists {
        ProgramState::StaleMissing { recorded }
    } else if let Some(t) = &target
        && !platform::same_path(&recorded, t)
    {
        ProgramState::StaleManaged {
            recorded,
            target: t.clone(),
        }
    } else {
        ProgramState::Aligned
    };
    Ok(ProgramResolution {
        name: name.to_string(),
        program,
        target,
        package,
        effective,
        state,
    })
}

fn find_bundled_target(
    own_bin_dir: Option<&Path>,
    own_exe: Option<&Path>,
    name: &str,
    program: &str,
) -> Option<PathBuf> {
    if name == crate::NAME
        && let Some(exe) = own_exe
        && is_standard_filename(exe, crate::PROGRAM)
        && exe.is_file()
    {
        return Some(exe.to_path_buf());
    }
    if let Some(dir) = own_bin_dir
        && let Some(p) = aigit_plugin_kit::platform::find_in_dir(dir, program)
    {
        return Some(p);
    }
    aigit_plugin_kit::platform::on_path(program)
}

/// 判断路径的文件名是否为标准的 `expected_stem`（Windows 下大小写不敏感匹配 `.exe`/`.cmd`/`.bat`）。
pub fn is_standard_filename(path: &Path, expected_stem: &str) -> bool {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if std::env::consts::EXE_SUFFIX.is_empty() {
        return file_name == expected_stem;
    }
    if file_name.eq_ignore_ascii_case(expected_stem) {
        return true;
    }
    for ext in [".exe", ".cmd", ".bat"] {
        if file_name.len() == expected_stem.len() + ext.len()
            && file_name.is_char_boundary(expected_stem.len())
            && file_name[..expected_stem.len()].eq_ignore_ascii_case(expected_stem)
            && file_name[expected_stem.len()..].eq_ignore_ascii_case(ext)
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
#[path = "program_tests.rs"]
mod tests;
