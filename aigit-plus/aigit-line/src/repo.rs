use aigit_plugin_kit::git::{self, Git, RepoDirs};
use aigit_plugin_kit::{Error, Result, err};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

pub struct Repo {
    pub git: Git,
    pub dirs: RepoDirs,
    pub root: PathBuf,
    start: PathBuf,
}

impl Repo {
    /// 看和改文件都要在工作目录里。
    pub fn open(start: &Path) -> Result<Self> {
        let dirs = git::discover_dirs(start, false)?;
        let root = dirs
            .worktree
            .clone()
            .ok_or_else(|| Error::new("not_a_worktree", "请在 Git 工作目录中运行 aigit line"))?;
        Self::at(start, dirs, root)
    }

    /// 登记和状态归整个仓库，在 `.git` 里也能运行，后台就是从那里叫的。
    pub fn open_center(start: &Path) -> Result<Self> {
        let dirs = git::discover_dirs(start, false)?;
        let root = dirs.worktree.clone().unwrap_or(dirs.common_dir.clone());
        Self::at(start, dirs, root)
    }

    fn at(start: &Path, dirs: RepoDirs, root: PathBuf) -> Result<Self> {
        let git = Git {
            data_dir: dirs.data_dir(),
            common_dir: dirs.common_dir.clone(),
            config_error: Some("config"),
        };
        let start = git::normalize_repo_path(start.canonicalize()?);
        Ok(Self {
            git,
            dirs,
            root,
            start,
        })
    }

    pub fn command(&self) -> Command {
        git::command_at(Some(&self.root), &self.dirs.git_dir)
    }

    pub fn tree(&self, object: &str) -> Result<String> {
        self.git.ok(&["rev-parse", &format!("{object}^{{tree}}")])
    }

    pub fn commit_tree(&self, tree: &str, parent: Option<&str>, message: &str) -> Result<String> {
        let mut cmd = self.command();
        cmd.args(["commit-tree", tree]);
        if let Some(parent) = parent {
            cmd.args(["-p", parent]);
        }
        for (key, value) in [
            ("GIT_AUTHOR_NAME", "aigit-line"),
            ("GIT_AUTHOR_EMAIL", "aigit-line@aigit.local"),
            ("GIT_COMMITTER_NAME", "aigit-line"),
            ("GIT_COMMITTER_EMAIL", "aigit-line@aigit.local"),
        ] {
            cmd.env(key, value);
        }
        Ok(git::output(&mut cmd, Some(message.as_bytes()))?
            .checked(|| "创建目录线提交".into())?
            .text())
    }

    pub fn scope(&self, path: Option<&str>) -> Result<PathBuf> {
        let path = self.start.join(path.unwrap_or("."));
        let mut absolute = PathBuf::new();
        for component in path.components() {
            match component {
                Component::ParentDir => {
                    absolute.pop();
                }
                Component::CurDir => {}
                component => absolute.push(component),
            }
        }
        let Ok(relative) = absolute.strip_prefix(&self.root) else {
            return err("path", "路径必须在当前工作目录内");
        };
        if relative
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
        {
            return err("path", "路径不能指向 Git 元数据");
        }
        Ok(relative.to_owned())
    }
}

pub fn in_scope(path: &str, scope: &Path) -> bool {
    scope.as_os_str().is_empty() || Path::new(path).starts_with(scope)
}
