//! Repository-local host adapters. Selection never starts the selected program.

mod hook;
mod process;
mod setup;
mod wake;

pub use hook::serve;
pub use process::invoke;
pub use setup::setup;
pub(crate) use wake::adapter;

use crate::hosts;
use aigit_plugin_kit::{git, platform};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const PREFIX: &str = "aigit-agent.host.";

#[derive(Default)]
struct Registry {
    programs: BTreeMap<String, Result<PathBuf, String>>,
}

impl Registry {
    fn read(cwd: &Path) -> Result<Self, String> {
        // Keep the original bytes until we know the path is representable in JSON.
        // A lossy UTF-8 conversion could select a different file.
        let mut cmd = git::command(cwd);
        cmd.env_remove("GIT_CONFIG").args([
            "config",
            "--local",
            "--null",
            "--get-regexp",
            r"^aigit-agent\.host\..*\.path$",
        ]);
        let out = git::output(&mut cmd, None).map_err(|e| e.message)?;
        let mut registry = Self::default();
        match out.code {
            1 => return Ok(registry),
            0 => {}
            _ => {
                return Err(format!(
                    "无法读取宿主登记，请检查仓库配置：{}",
                    out.stderr.trim()
                ));
            }
        }
        for record in out.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let mut parts = record.splitn(2, |b| *b == b'\n');
            let key = String::from_utf8_lossy(parts.next().unwrap());
            let id = key
                .strip_prefix(PREFIX)
                .and_then(|rest| rest.strip_suffix(".path"))
                .ok_or_else(|| format!("无法识别宿主配置 {key}"))?;
            let path = std::str::from_utf8(parts.next().unwrap_or_default())
                .map(PathBuf::from)
                .map_err(|_| format!("请为 {key} 登记 UTF-8 路径"));
            registry
                .programs
                .entry(id.to_owned())
                .and_modify(|old| *old = Err(format!("{key} 重复登记，请只保留一个值")))
                .or_insert(path);
        }
        Ok(registry)
    }

    fn program(&self, id: &str) -> Result<PathBuf, String> {
        if id.len() > 48
            || !id.starts_with(|c: char| c.is_ascii_lowercase())
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(format!("宿主名 {id:?} 无效，请使用 [a-z][a-z0-9-]{{0,47}}"));
        }
        if hosts::by_name(id).is_some() {
            return Err(format!("{id} 是内置宿主，请为外部宿主改名"));
        }
        let path = self
            .programs
            .get(id)
            .ok_or_else(|| {
                format!("宿主 {id} 未登记，请用 git config --local {PREFIX}{id}.path 登记绝对路径")
            })?
            .as_ref()
            .map_err(Clone::clone)?;
        check_program(path)?;
        Ok(path.clone())
    }
}

fn check_program(path: &Path) -> Result<(), String> {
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

/// Resolve exactly one local registration, without invoking an adapter or searching PATH.
pub fn selected(cwd: &Path, id: &str) -> Result<PathBuf, String> {
    Registry::read(cwd)?.program(id)
}
