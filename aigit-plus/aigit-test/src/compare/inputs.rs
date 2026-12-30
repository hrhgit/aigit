//! Observe the files that a command and its declared block depend on.

use super::Options;
use crate::bisect::EvalCtx;
use crate::config::Config;
use crate::git::Repo;
use crate::hash::{push_bytes, push_field, sha256_hex};
use crate::state::StateDb;
use crate::{Error, Result, auto, platform, schedule};
use aigit_plugin_kit::git;
use aigit_plugin_kit::hash::Sha256;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Inputs {
    invocation: String,
    environment: String,
    files: String,
}

impl Inputs {
    pub(super) fn read(
        dir: &Path,
        argv: &[OsString],
        cmd: &Command,
        options: &Options<'_>,
    ) -> Result<Self> {
        let mut env: BTreeMap<_, _> = std::env::vars_os().collect();
        for (name, value) in cmd.get_envs() {
            env.remove(name);
            if let Some(value) = value {
                env.insert(name.to_owned(), value.to_owned());
            }
        }
        // Replaced by the runner for each request. Their contents and the test's
        // interactions with them can still produce disagreements.
        for name in ["TMPDIR", "TMP", "TEMP", schedule::PARENT_ENV] {
            env.remove(OsStr::new(name));
        }

        let program = program_path(dir, &argv[0], env.get(OsStr::new("PATH")))?;
        let mut invocation = Vec::new();
        for part in [
            std::env::consts::OS,
            std::env::consts::ARCH,
            crate::bisect::CACHE_VERSION,
        ] {
            push_field(&mut invocation, part);
        }
        push_path(&mut invocation, dir);
        push_path(&mut invocation, &program);
        for arg in argv {
            push_bytes(&mut invocation, arg.as_encoded_bytes());
        }
        let report = options.report.map(|report| dir.join(report));
        let mut paths: BTreeSet<PathBuf> =
            options.inputs.iter().map(|path| dir.join(path)).collect();
        paths.insert(program);
        let mut files = Vec::new();
        if let Some(name) = options.block {
            add_block_paths(dir, name, &mut paths, &mut files)?;
        }
        push_path(&mut invocation, report.as_deref().unwrap_or(Path::new("")));
        for path in paths {
            push_path(&mut files, &path);
            record_file(&mut files, &path)?;
        }

        let mut environment = Vec::new();
        for (name, value) in env {
            push_bytes(&mut environment, name.as_encoded_bytes());
            push_bytes(&mut environment, value.as_encoded_bytes());
        }
        Ok(Self {
            invocation: sha256_hex(&invocation),
            environment: sha256_hex(&environment),
            files: sha256_hex(&files),
        })
    }
}

fn push_path(buf: &mut Vec<u8>, path: &Path) {
    push_bytes(buf, path.as_os_str().as_encoded_bytes());
}

fn program_path(dir: &Path, program: &OsStr, path: Option<&OsString>) -> Result<PathBuf> {
    let named = Path::new(program);
    let found = if named.is_absolute() || named.parent().is_some_and(|p| !p.as_os_str().is_empty())
    {
        Some(dir.join(named)).filter(|p| p.is_file())
    } else {
        program.to_str().zip(path).and_then(|(name, path)| {
            std::env::split_paths(path)
                .map(|entry| dir.join(entry))
                .find_map(|entry| aigit_plugin_kit::platform::find_in_dir(&entry, name))
        })
    };
    found.ok_or_else(|| Error::new("compare_input", "无法确定测试命令的实际程序文件"))
}

fn record_file(buf: &mut Vec<u8>, path: &Path) -> Result<()> {
    let entry = match fs::symlink_metadata(path) {
        Ok(entry) => entry,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            push_field(buf, "missing");
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    if entry.is_symlink() {
        push_field(buf, "symlink");
        push_path(buf, &fs::read_link(path)?);
        push_path(buf, &path.canonicalize()?);
    }
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return crate::err(
            "compare_input",
            format!("对照输入不是普通文件：{}", path.display()),
        );
    }
    push_field(buf, "file");
    push_field(buf, &platform::file_mode(&meta.permissions()).to_string());
    push_field(buf, &Sha256::digest_reader(File::open(path)?)?);
    Ok(())
}

fn add_block_paths(
    dir: &Path,
    name: &str,
    paths: &mut BTreeSet<PathBuf>,
    key: &mut Vec<u8>,
) -> Result<()> {
    let repo = Repo::discover(dir)?;
    let dirs = git::discover_dirs(dir, false)?;
    let root = dirs
        .worktree
        .as_ref()
        .ok_or_else(|| Error::new("compare_input", "块对照需要工作目录"))?;
    let config = Config::load(&repo)?;
    let mut unit = config
        .all_blocks(false)
        .into_iter()
        .find(|unit| unit.name == name)
        .ok_or_else(|| Error::new("compare_input", format!("找不到测试块 {name}")))?;
    push_field(key, &crate::evidence::unit_def(&config, &unit));

    let mut extra = BTreeSet::new();
    if config.auto_blocks && !unit.whole_tree {
        unit.whole_tree = true;
        if config.read_set
            && let Some(db) = StateDb::open_for_comparison(&repo.state_dir)?
        {
            let head = git::output(git::command_for(&dirs).args(["rev-parse", "HEAD"]), None)?
                .checked(|| "查工作目录的 HEAD".into())?
                .text();
            let mut ctx = EvalCtx::new(&repo, &db, &config, &head);
            if !ctx.is_cold_block(&unit.key)? {
                extra = auto::cache_deps(&mut ctx, &unit, &head)?;
                unit.whole_tree = false;
            }
        }
    }
    push_field(key, if unit.whole_tree { "whole" } else { "part" });
    let output = git::output(
        git::command_for(&dirs).args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ]),
        None,
    )?
    .checked(|| "列出工作目录的文件".into())?;
    let listed = std::str::from_utf8(&output.stdout)
        .map_err(|_| Error::new("compare_input", "工作目录含有无法按块匹配的文件名"))?;
    paths.extend(
        listed
            .split_terminator('\0')
            .filter(|path| unit.includes_input(&config.globals, &extra, path))
            .chain(extra.iter().map(String::as_str))
            .map(|path| root.join(path)),
    );
    Ok(())
}
