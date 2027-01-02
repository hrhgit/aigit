//! 安装宿主包、核对配置与文件归属。
mod agy;
mod bundled;
mod claude;
mod codex;
mod dsh;
pub mod setup;
pub use bundled::Bundled;

use aigit_plugin_kit::{Error, git, platform};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const PREFIX: &str = "aigit-agent.host.";
pub const MAX_ID_LEN: usize = 48;

pub fn path_key(id: &str) -> String {
    format!("{PREFIX}{id}.path")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdKind {
    Valid,
    Invalid,
}

pub fn classify_id(id: &str) -> IdKind {
    if id.len() > MAX_ID_LEN
        || !id.starts_with(|c: char| c.is_ascii_lowercase())
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        IdKind::Invalid
    } else {
        IdKind::Valid
    }
}

#[derive(Default)]
pub struct Registry {
    programs: BTreeMap<String, Result<PathBuf, String>>,
    order: Vec<String>,
}

impl Registry {
    /// Use either a worktree command or the installer's common-dir command.
    pub fn read(mut cmd: Command) -> aigit_plugin_kit::Result<Self> {
        // Keep the original bytes until we know the path is representable in JSON.
        // A lossy UTF-8 conversion could select a different file.
        cmd.env_remove("GIT_CONFIG").args([
            "config",
            "--local",
            "--null",
            "--get-regexp",
            r"^aigit-agent\.host\..*\.path$",
        ]);
        let out = git::output(&mut cmd, None)?;
        let mut registry = Self::default();
        match out.code {
            1 => return Ok(registry),
            0 => {}
            _ => {
                return Err(Error::new(
                    "config",
                    format!("无法读取宿主登记，请检查仓库配置：{}", out.stderr.trim()),
                ));
            }
        }
        for record in out.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let mut parts = record.splitn(2, |b| *b == b'\n');
            let key = String::from_utf8_lossy(parts.next().unwrap());
            let id = key
                .strip_prefix(PREFIX)
                .and_then(|rest| rest.strip_suffix(".path"))
                .ok_or_else(|| Error::new("config", format!("无法识别宿主配置 {key}")))?;
            let path = std::str::from_utf8(parts.next().unwrap_or_default())
                .map(PathBuf::from)
                .map_err(|_| format!("请为 {key} 登记 UTF-8 路径"));
            if let Some(old) = registry.programs.get_mut(id) {
                *old = Err(format!("{key} 重复登记，请只保留一个值"));
            } else {
                registry.order.push(id.to_owned());
                registry.programs.insert(id.to_owned(), path);
            }
        }
        Ok(registry)
    }

    /// The installer reports configuration order, the v1 batch protocol uses name order.
    pub fn ids(&self) -> &[String] {
        &self.order
    }

    pub fn sorted_ids(&self) -> impl Iterator<Item = &String> {
        self.programs.keys()
    }

    /// Raw configured entry for `id`, or `None` when not explicitly registered.
    pub fn entry(&self, id: &str) -> Option<Result<&Path, &str>> {
        self.programs
            .get(id)
            .map(|r| r.as_deref().map_err(String::as_str))
    }

    /// Clone all raw entries for disk caching.
    pub fn to_map(&self) -> BTreeMap<String, Result<PathBuf, String>> {
        self.programs.clone()
    }

    /// Reconstruct a registry from cached entries.
    pub fn from_map(programs: BTreeMap<String, Result<PathBuf, String>>) -> Self {
        let order = programs.keys().cloned().collect();
        Self { programs, order }
    }

    /// A unique configured path, including a missing program for diagnostics.
    pub fn path(&self, id: &str) -> Result<&Path, String> {
        match classify_id(id) {
            IdKind::Invalid => {
                return Err(format!("宿主名 {id:?} 无效，请使用 [a-z][a-z0-9-]{{0,47}}"));
            }
            IdKind::Valid => {}
        }
        self.programs
            .get(id)
            .ok_or_else(|| {
                format!("宿主 {id} 未登记，请用 git config --local {PREFIX}{id}.path 登记绝对路径")
            })?
            .as_deref()
            .map_err(Clone::clone)
    }

    pub fn program(&self, id: &str) -> Result<PathBuf, String> {
        let path = self.path(id)?;
        check_program(path)?;
        Ok(path.to_owned())
    }
}

pub fn check_program(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!(
            "请登记宿主程序的绝对路径，当前为 {}",
            path.display()
        ));
    }
    let found = path
        .parent()
        .zip(path.file_name().and_then(|n| n.to_str()))
        .and_then(|(dir, name)| platform::find_in_dir(dir, name));
    if found.as_deref() != Some(path) || !path.is_file() {
        return Err(format!(
            "宿主程序 {} 缺失或不可执行，请恢复该程序或修正登记",
            path.display()
        ));
    }
    Ok(())
}

impl Bundled {
    pub fn install(
        self,
        c: &crate::ext_hosts::Call,
        program: &Path,
    ) -> crate::ext_hosts::HostResult {
        use crate::ext_hosts::HostResult;
        let id = self.as_str();
        let req = setup::Request {
            program: program.display().to_string(),
            dirs: c.dirs.clone(),
            op: c.op,
            scope: c.scope,
        };
        let mut answer = HostResult::failed(id, "");
        if !self.supports_project() && !req.global() {
            answer.message = format!("{id} 仅支持用户全局范围");
            answer.written = Some(false);
            return answer;
        }
        let result = match self {
            Self::Claude => claude::execute(&req),
            Self::Agy => agy::execute(&req),
            Self::Codex => codex::execute(&req),
            Self::Dsh => dsh::execute(&req),
        };
        match result {
            Ok(report) => {
                answer.scopes = Some(if self.supports_project() {
                    vec!["project".into(), "global".into()]
                } else {
                    vec!["global".into()]
                });
                answer.affects = report.affects;
                answer.notices = report.notices;
                answer.message = report.message;
                for item in report.items {
                    match serde_json::from_value(item) {
                        Ok(item) => answer.items.push(item),
                        Err(e) => return HostResult::failed(id, e.to_string()),
                    }
                }
                answer.ok = true;
            }
            Err(e) => {
                answer.message = e.message;
                answer.written = Some(e.written);
            }
        }
        answer
    }
}
