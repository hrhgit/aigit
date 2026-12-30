//! Observe the files that a command and its declared block depend on.

use super::Options;
use crate::bisect::EvalCtx;
use crate::config::{Config, TestUnit};
use crate::fingerprint::{Seen, Store};
use crate::git::Repo;
use crate::hash::{push_bytes, push_field};
use crate::state::StateDb;
use crate::{Error, Result, auto, schedule};
use aigit_plugin_kit::git;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::JoinHandle;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Inputs {
    invocation: String,
    environment: String,
    files: String,
}

/// What to look at, settled before the command starts. Afterwards only the
/// files can differ, so only they are looked at again.
pub(super) struct Scope {
    invocation: String,
    environment: String,
    definition: Vec<u8>,
    paths: BTreeSet<PathBuf>,
    block: Option<Block>,
}

struct Block {
    dirs: git::RepoDirs,
    root: PathBuf,
    unit: TestUnit,
    globals: Vec<String>,
    extra: BTreeSet<String>,
    /// Asked for while the settings were being read; the first look uses it.
    listing: Cell<Option<Listing>>,
}

type Listing = JoinHandle<Result<Vec<u8>>>;

impl Scope {
    pub(super) fn new(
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
        let mut definition = Vec::new();
        let block = options
            .block
            .map(|name| Block::find(dir, name, &mut definition))
            .transpose()?;
        push_path(&mut invocation, report.as_deref().unwrap_or(Path::new("")));

        let mut environment = Vec::new();
        for (name, value) in env {
            push_bytes(&mut environment, name.as_encoded_bytes());
            push_bytes(&mut environment, value.as_encoded_bytes());
        }
        Ok(Self {
            invocation: summary(&invocation),
            environment: summary(&environment),
            definition,
            paths,
            block,
        })
    }

    pub(super) fn read(&self) -> Result<Inputs> {
        let mut paths = self.paths.clone();
        if let Some(block) = &self.block {
            block.add_paths(&mut paths)?;
        }
        let mut files = self.definition.clone();
        record_files(&mut files, &paths.into_iter().collect::<Vec<_>>())?;
        Ok(Inputs {
            invocation: self.invocation.clone(),
            environment: self.environment.clone(),
            files: summary(&files),
        })
    }
}

fn summary(fields: &[u8]) -> String {
    blake3::hash(fields).to_hex().to_string()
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

fn record_files(buf: &mut Vec<u8>, paths: &[PathBuf]) -> Result<()> {
    let mut store = Store::open();
    let seen = store.look(paths)?;
    store.save();
    for (path, seen) in paths.iter().zip(seen) {
        push_path(buf, path);
        let Some(Seen { look, digest }) = seen else {
            push_field(buf, "missing");
            continue;
        };
        if look.is_link {
            push_field(buf, "symlink");
            push_path(buf, &fs::read_link(path)?);
            push_path(buf, &path.canonicalize()?);
        }
        let digest = digest.ok_or_else(|| {
            let message = format!("对照输入不是普通文件：{}", path.display());
            Error::new("compare_input", message)
        })?;
        push_field(buf, "file");
        push_field(buf, &look.mode.to_string());
        push_bytes(buf, &digest);
    }
    Ok(())
}

impl Block {
    fn find(dir: &Path, name: &str, key: &mut Vec<u8>) -> Result<Self> {
        let repo = Repo::discover(dir)?;
        let dirs = git::discover_dirs(dir, false)?;
        let root = dirs
            .worktree
            .clone()
            .ok_or_else(|| Error::new("compare_input", "块对照需要工作目录"))?;
        let listing = Cell::new(Some(std::thread::spawn({
            let dirs = dirs.clone();
            move || list(&dirs)
        })));
        let config = Config::load_blocks(&repo)?;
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
        Ok(Self {
            dirs,
            root,
            unit,
            globals: config.globals,
            extra,
            listing,
        })
    }

    fn add_paths(&self, paths: &mut BTreeSet<PathBuf>) -> Result<()> {
        let listed = match self.listing.take() {
            Some(listing) => listing.join().expect("listing files does not panic"),
            None => list(&self.dirs),
        }?;
        let listed = std::str::from_utf8(&listed)
            .map_err(|_| Error::new("compare_input", "工作目录含有无法按块匹配的文件名"))?;
        paths.extend(
            listed
                .split_terminator('\0')
                .filter(|path| self.unit.includes_input(&self.globals, &self.extra, path))
                .chain(self.extra.iter().map(String::as_str))
                .map(|path| self.root.join(path)),
        );
        Ok(())
    }
}

fn list(dirs: &git::RepoDirs) -> Result<Vec<u8>> {
    let args = [
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ];
    let output = git::output(git::command_for(dirs).args(args), None)?;
    Ok(output.checked(|| "列出工作目录的文件".into())?.stdout)
}
