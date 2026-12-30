use crate::repo::Repo;
use aigit_plugin_kit::{Error, Result, aigit, center, err, git};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

pub struct Snapshot {
    pub base: String,
    pub session: Option<String>,
    pub conflicted: bool,
    pub tree: String,
    head: String,
}

pub struct Work<'a> {
    repo: &'a Repo,
    temp: TempDir,
    hold: String,
    pub snapshot: Snapshot,
}

impl<'a> Work<'a> {
    pub fn open(repo: &'a Repo) -> Result<Self> {
        let temp = tempfile::Builder::new().prefix("aigit-line-").tempdir()?;
        let hold = temp
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        aigit::hold(&repo.root, &hold, Some(3600))?;
        let result = Self::publish(repo, &temp);
        if result.is_err() {
            let _ = aigit::hold(&repo.root, &hold, None);
        }
        Ok(Self {
            repo,
            temp,
            hold,
            snapshot: result?,
        })
    }

    fn publish(repo: &Repo, temp: &TempDir) -> Result<Snapshot> {
        let status = center::command_json(&repo.root, &["status", "--no-plugins"])?;
        check_idle(&status)?;
        let published = center::command_json(&repo.root, &["publish"])?;
        let base = field(&published, "base")?;
        let base_tree = repo.git.ok(&["rev-parse", &format!("{base}^{{tree}}")])?;
        let version = published["carried_version"].as_str();
        let recorded = match version {
            Some(version) => repo
                .git
                .ok(&["rev-parse", &format!("{version}^{{tree}}")])?,
            None => base_tree.clone(),
        };
        let mut index = Index::new(repo, temp.path().join("current"));
        index.run(&["read-tree", &recorded], None)?;
        let observed = index.refresh()?;
        if observed != recorded && (published["published"].is_string() || observed != base_tree) {
            return err("changed", "工作目录在发布快照后发生变化，请重试");
        }
        let other = index.run(&["ls-files", "--others", "--exclude-standard", "-z"], None)?;
        if !other.stdout.is_empty() {
            return err("changed", "工作目录在发布快照后出现未记录文件，请重试");
        }
        let head = field(&published, "head")?.to_owned();
        let session = std::env::var("AIGIT_AGENT")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if observed == recorded
                    && version == published["status"]["version"]["commit"].as_str()
                {
                    published["status"]["version"]["who"]["agent"]
                        .as_str()
                        .map(str::to_owned)
                } else {
                    None
                }
            });
        Ok(Snapshot {
            tree: observed,
            head,
            base: base.to_owned(),
            session,
            conflicted: has_conflicts(&published),
        })
    }

    pub fn apply(&self, target: &str, scope: &Path) -> Result<Outcome> {
        let current = &self.snapshot.tree;
        let delta = diff(self.repo, current, target, scope)?;
        if delta.is_empty() {
            return Ok(Outcome::Written(Vec::new()));
        }

        let mut desired = Index::new(self.repo, self.temp.path().join("desired"));
        desired.run(&["read-tree", current], None)?;
        desired.run(
            &["update-index", "-z", "--index-info"],
            Some(&edits(&delta)),
        )?;
        let target = desired.run(&["write-tree"], None)?.text();
        if !scope.as_os_str().is_empty() {
            // update-index can implicitly replace a file that occupies an
            // ancestor of an added path. Keep that replacement out of scope.
            let composed = diff(self.repo, current, &target, Path::new(""))?;
            let outside: Vec<_> = composed
                .keys()
                .filter(|path| !delta.contains_key(*path))
                .map(|path| display(path))
                .collect();
            if !outside.is_empty() {
                return Ok(Outcome::OutsideScope(outside));
            }
        }

        let mut index = Index::new(self.repo, self.temp.path().join("current"));
        // Refresh the private index immediately before read-tree checks the
        // working files and installs the delta.
        if index.refresh()? != *current
            || git::output(
                self.repo.command().args(["rev-parse", "--verify", "HEAD"]),
                None,
            )?
            .checked(|| "复核工作目录 HEAD".into())?
            .text()
                != self.snapshot.head
        {
            return err("changed", "工作目录的文件已变化，未写入，请重试");
        }
        let others = index.run(&["ls-files", "--others", "-z"], None)?;
        let collisions = collisions(&delta, &others.stdout);
        if !collisions.is_empty() {
            return Ok(Outcome::Occupied(collisions));
        }
        index.run(
            &[
                "read-tree",
                "--no-sparse-checkout",
                "--no-recurse-submodules",
                "-m",
                "-u",
                current,
                &target,
            ],
            None,
        )?;
        Ok(Outcome::Written(
            delta.keys().map(|path| display(path)).collect(),
        ))
    }
}

impl Drop for Work<'_> {
    fn drop(&mut self) {
        if let Err(error) = aigit::hold(&self.repo.root, &self.hold, None) {
            aigit_plugin_kit::warn!(code = error.code, "aigit-line: {}", error.message);
        }
    }
}

pub enum Outcome {
    Written(Vec<String>),
    Occupied(Vec<String>),
    OutsideScope(Vec<String>),
}

pub fn field<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .ok_or_else(|| Error::new("aigit", format!("aigit 回答缺少 {field}")))
}

pub fn has_conflicts(status: &Value) -> bool {
    [&status["pending"], &status["status"]["conflicts"]]
        .into_iter()
        .any(|value| value.as_array().is_some_and(|items| !items.is_empty()))
}

pub fn check_idle(status: &Value) -> Result<()> {
    let nonempty = |value: &Value| value.as_array().is_some_and(|items| !items.is_empty());
    if status["unfinished_write"] == true
        || !status["merging"].is_null()
        || !status["following"].is_null()
        || nonempty(&status["unresolved"])
    {
        return err(
            "merging",
            "先用 aigit merge 或 aigit sync 处理尚未完成的并入",
        );
    }
    Ok(())
}

struct Index<'a> {
    repo: &'a Repo,
    path: PathBuf,
}

impl<'a> Index<'a> {
    fn new(repo: &'a Repo, path: PathBuf) -> Self {
        Self { repo, path }
    }

    fn command(&self) -> Command {
        let mut cmd = self.repo.command();
        cmd.env("GIT_INDEX_FILE", &self.path).args([
            "-c",
            "core.sparseCheckout=false",
            "-c",
            "index.sparse=false",
        ]);
        // The hook attached to the caller's index must not see a temporary index.
        let mut config = std::ffi::OsString::from("core.hooksPath=");
        config.push(self.path.parent().unwrap());
        cmd.arg("-c").arg(config);
        cmd
    }

    fn run(&mut self, args: &[&str], input: Option<&[u8]>) -> Result<git::Out> {
        git::output(self.command().args(args), input)?.checked(|| format!("git {}", args[0]))
    }

    fn refresh(&mut self) -> Result<String> {
        self.run(&["add", "-u", "--", "."], None)?;
        Ok(self.run(&["write-tree"], None)?.text())
    }
}

struct Edit {
    mode: Vec<u8>,
    oid: Vec<u8>,
}

type Delta = BTreeMap<Vec<u8>, Edit>;

fn diff(repo: &Repo, current: &str, target: &str, scope: &Path) -> Result<Delta> {
    let out = git::output(
        repo.command()
            .env("GIT_LITERAL_PATHSPECS", "1")
            .args([
                "diff-tree",
                "--no-commit-id",
                "--raw",
                "--no-abbrev",
                "--no-renames",
                "-r",
                "-z",
                current,
                target,
                "--",
            ])
            .args((!scope.as_os_str().is_empty()).then_some(scope)),
        None,
    )?
    .checked(|| "比较目录快照".into())?;
    let mut fields = out.stdout.split(|b| *b == 0);
    let mut delta = BTreeMap::new();
    while let Some(header) = fields.next().filter(|header| !header.is_empty()) {
        let info: Vec<_> = header.split(|b| *b == b' ').collect();
        if info.len() != 5 {
            return err("git", "无法读取 Git 快照差异");
        }
        let Some(path) = fields.next() else {
            return err("git", "Git 快照差异缺少路径");
        };
        if info[0] == b":160000" || info[1] == b"160000" {
            return err("submodule", format!("请单独处理子模块 {}", display(path)));
        }
        delta.insert(
            path.to_vec(),
            Edit {
                mode: info[1].to_vec(),
                oid: info[3].to_vec(),
            },
        );
    }
    Ok(delta)
}

fn edits(delta: &Delta) -> Vec<u8> {
    let mut input = Vec::new();
    // A file can replace a directory or vice versa, so remove before adding.
    for deleted in [true, false] {
        for (path, edit) in delta {
            if (edit.mode == b"000000") == deleted {
                input.extend(
                    [
                        edit.mode.as_slice(),
                        b" ",
                        edit.oid.as_slice(),
                        b"\t",
                        path,
                        b"\0",
                    ]
                    .concat(),
                );
            }
        }
    }
    input
}

fn collisions(delta: &Delta, raw: &[u8]) -> Vec<String> {
    let paths: BTreeSet<_> = delta.keys().map(Vec::as_slice).collect();
    raw.split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| path.strip_suffix(b"/").unwrap_or(path))
        .filter(|path| {
            if paths.contains(path) || ancestors(path).any(|parent| paths.contains(parent)) {
                return true;
            }
            let mut prefix = path.to_vec();
            prefix.push(b'/');
            paths
                .range(prefix.as_slice()..)
                .next()
                .is_some_and(|next| next.starts_with(&prefix))
        })
        .map(display)
        .collect()
}

fn ancestors(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    path.iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'/')
        .map(|(i, _)| &path[..i])
}

fn display(path: &[u8]) -> String {
    String::from_utf8_lossy(path).into_owned()
}
