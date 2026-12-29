use aigit_plugin_kit::fileclass::{Matcher, Rules};
use aigit_plugin_kit::git::{Git, Out, output};
use aigit_plugin_kit::{Result, err};
use std::collections::BTreeSet;

pub type Paths = BTreeSet<String>;

pub fn paths(git: &Git, from: &str, to: &str) -> Result<Paths> {
    let out = git.checked(&[
        "diff-tree",
        "--no-commit-id",
        "--name-only",
        "--no-renames",
        "-r",
        "-z",
        from,
        to,
    ])?;
    split_paths(&out.stdout)
}

fn split_paths(bytes: &[u8]) -> Result<Paths> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| aigit_plugin_kit::Error::new("path", "停放遇到无法用 UTF-8 表示的路径"))?;
    Ok(text.split_terminator('\0').map(str::to_owned).collect())
}

pub struct Scope {
    generated: Rules,
    matcher: Matcher,
}

impl Scope {
    pub fn new(git: &Git) -> Result<Self> {
        let mut patterns = git.config_all("aigit.generated")?;
        patterns.push("Cargo.lock".into());
        Ok(Self {
            generated: Rules::from_patterns(patterns),
            matcher: Matcher::default(),
        })
    }

    pub fn relevant(&mut self, paths: Paths) -> Result<Paths> {
        let paths: Vec<_> = paths
            .into_iter()
            .filter(|path| !path.ends_with(".md"))
            .collect();
        let matches = self.matcher.matches(&self.generated, &paths)?;
        Ok(paths
            .into_iter()
            .zip(matches)
            .filter_map(|(path, generated)| (!generated).then_some(path))
            .collect())
    }
}

pub struct Merge {
    pub tree: String,
    pub conflicts: Paths,
}

fn merge(git: &Git, base: Option<&str>, ours: &str, theirs: &str) -> Result<Merge> {
    let attr = format!("--attr-source={ours}");
    let mut args = vec![
        &attr[..],
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        "-z",
    ];
    let base_opt = base.map(|base| format!("--merge-base={base}"));
    if let Some(option) = &base_opt {
        args.push(option);
    }
    args.extend([ours, theirs]);
    let out = git.run(&args)?;
    if !matches!(out.code, 0 | 1) {
        out.checked(|| "git merge-tree".into())?;
        unreachable!();
    }
    let mut fields = out.stdout.splitn(2, |&byte| byte == 0);
    let tree = fields.next().unwrap_or_default();
    let paths = fields.next().unwrap_or_default();
    let tree = String::from_utf8_lossy(tree).trim().to_owned();
    if tree.is_empty() {
        return err("git", "git merge-tree 没有返回树");
    }
    Ok(Merge {
        tree,
        conflicts: split_paths(paths)?,
    })
}

pub fn remerge(git: &Git, ours: &str, theirs: &str) -> Result<Merge> {
    merge(git, None, ours, theirs)
}

pub fn transfer(git: &Git, base: &str, ours: &str, theirs: &str, keep_docs: bool) -> Result<Merge> {
    let mut result = merge(git, Some(base), ours, theirs)?;
    if keep_docs
        && !result.conflicts.is_empty()
        && result.conflicts.iter().all(|path| path.ends_with(".md"))
    {
        result.tree = keep_paths(git, &result.tree, ours, &result.conflicts)?;
        result.conflicts.clear();
    }
    Ok(result)
}

pub fn restored(git: &Git, park: &Park, onto: &str) -> Result<Merge> {
    transfer(git, &park.commit, onto, &park.parent, false)
}

pub fn joined_base(
    git: &Git,
    park: &Park,
    base: &str,
) -> Result<std::result::Result<String, Problem>> {
    let merged = restored(git, park, base)?;
    if !merged.conflicts.is_empty() {
        return Ok(Err(Problem::conflict(
            "停下的内容和接手基线有冲突",
            &merged.conflicts,
        )));
    }
    let joined = if merged.tree == git.tree_of(base)? {
        base.to_owned()
    } else {
        commit(git, base, &merged.tree, "aigit-park: 计算接手基线")?
    };
    Ok(Ok(joined))
}

fn keep_paths(git: &Git, tree: &str, ours: &str, paths: &Paths) -> Result<String> {
    let temp = tempfile::tempdir()?;
    let run = |args: &[&str], input: Option<&[u8]>| -> Result<Out> {
        let mut cmd = git.command();
        cmd.env("GIT_INDEX_FILE", temp.path().join("index"))
            .env("GIT_WORK_TREE", temp.path())
            .args(args);
        output(&mut cmd, input)?.checked(|| format!("git {}", args.join(" ")))
    };
    run(&["read-tree", tree], None)?;
    let src = format!("--source={ours}");
    let input: String = paths
        .iter()
        .map(|path| format!(":(top,literal){path}\0"))
        .collect();
    run(
        &[
            "restore",
            "--staged",
            &src,
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ],
        Some(input.as_bytes()),
    )?;
    Ok(run(&["write-tree"], None)?.text())
}

pub fn commit(git: &Git, parent: &str, tree: &str, message: &str) -> Result<String> {
    let mut cmd = git.command();
    cmd.args([
        "-c",
        "commit.gpgSign=false",
        "commit-tree",
        tree,
        "-p",
        parent,
        "-F",
        "-",
    ]);
    Ok(output(&mut cmd, Some(message.as_bytes()))?
        .checked(|| "git commit-tree".into())?
        .text())
}
use crate::history::Park;
use crate::state::Problem;
