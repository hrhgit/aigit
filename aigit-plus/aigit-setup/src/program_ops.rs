//! 直接启动本次选中的程序。安装成功后才切换自动登记。

use crate::program::{ProgramResolution, ProgramState, self_bin_dir};
use crate::{Error, Result};
use aigit_plugin_kit::{aigit, git::Git};
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::{Command, Output};

pub(crate) fn prepend_path_dir(dir: &Path, current: Option<&OsStr>) -> Result<OsString> {
    let mut dirs = vec![dir.to_path_buf()];
    if let Some(cur) = current {
        dirs.extend(std::env::split_paths(cur).filter(|d| !d.as_os_str().is_empty() && d != dir));
    }
    std::env::join_paths(dirs).map_err(|e| Error::new("config", format!("无法构造安装路径：{e}")))
}

impl ProgramResolution {
    /// 和 `--check` 的实际分派位置分开，允许旧登记仍在时直接运行新版。
    pub(crate) fn selected(&self) -> Result<&Path> {
        let selected = match &self.state {
            ProgramState::BrokenCustom { .. } => None,
            ProgramState::Pinned => self.effective.as_deref(),
            _ => self.target.as_deref().or(self.effective.as_deref()),
        };
        selected.ok_or_else(|| {
            let msg = self
                .problem_and_hint()
                .map(|v| v.0)
                .unwrap_or_else(|| format!("找不到程序 {}", self.program));
            Error::new(
                if self.is_blocked_custom() {
                    "config"
                } else {
                    "plugin_not_found"
                },
                msg,
            )
        })
    }

    /// 子程序只登记插件点。最后一次配置写入才把后续调用切到新程序。
    pub(crate) fn commit_install(&self, git: Option<&Git>) -> Result<bool> {
        let Some(git) = git else { return Ok(false) };
        if matches!(self.state, ProgramState::Pinned) {
            return Ok(false);
        }
        let key = format!("aigit.{}.registered", self.name);
        let target = self.selected()?;
        if git
            .config_local(&key)?
            .is_some_and(|p| crate::platform::same_path(Path::new(&p), target))
        {
            return Ok(false);
        }
        let path = target
            .to_str()
            .ok_or_else(|| Error::new("config", "程序路径不是 UTF-8"))?;
        git.set_local_config(&key, path)?;
        Ok(true)
    }

    pub(crate) fn prepare(&self, cmd: &mut Command) -> Result<()> {
        let mut path = std::env::var_os("PATH");
        if let Some(bin) = self_bin_dir() {
            path = Some(prepend_path_dir(&bin, path.as_deref())?);
        }
        if let Some(bin) = self.package_bin() {
            path = Some(prepend_path_dir(bin, path.as_deref())?);
        }
        if let Some(path) = path {
            cmd.env("PATH", path);
        }
        Ok(())
    }

    pub(crate) fn run_plugin(&self, cwd: &Path, args: &[&str]) -> Result<Output> {
        let exe = self.selected()?;
        let mut cmd = aigit::command_with(cwd, Some(exe.as_os_str()));
        cmd.env("AIGIT_EXE", aigit::exe()).args(args);
        if args.first() == Some(&"install") {
            cmd.env("AIGIT_DEFER_PROGRAM", &self.name);
        }
        self.prepare(&mut cmd)?;
        aigit::output(&mut cmd, None)
            .ok_or_else(|| Error::new("plugin_exec", format!("无法运行 {}", exe.display())))
    }

    pub(crate) fn register(&self, cwd: &Path, points: &[aigit::Point]) -> Result<bool> {
        self.selected()?;
        self.set_points(cwd, points, true)
    }

    pub(crate) fn unregister(&self, cwd: &Path, points: &[aigit::Point]) -> Result<bool> {
        self.set_points(cwd, points, false)
    }

    fn set_points(&self, cwd: &Path, points: &[aigit::Point], on: bool) -> Result<bool> {
        let mut cmd = aigit::command(cwd);
        self.prepare(&mut cmd)?;
        let flags: Vec<_> = points.iter().map(|p| p.flag()).collect();
        let result = aigit::set_points_with(&mut cmd, &self.name, &flags, on)?;
        Ok(result["changed"] == true)
    }
}
