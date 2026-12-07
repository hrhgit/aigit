//! 运行 git：找仓库、读配置、读树和文件、搜名字、读主干的历史和说明。

use crate::{EarlyError, Result, err};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const MAIN_REF: &str = "refs/aigit/main";

/// 这个仓库：git 公共目录、aigit 数据目录、插件自己的目录。
#[derive(Debug, Clone)]
pub struct Repo {
    pub common_dir: PathBuf,
    pub aigit_dir: PathBuf,
    pub state_dir: PathBuf,
}

/// 一条 git 命令的结果。
pub struct Out {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// 主干第一父提交线上的一个提交。
#[derive(Debug, Clone)]
pub struct MainCommit {
    pub commit: String,
    pub time: i64,
    pub change: Option<String>,
    pub note: String,
}

impl Repo {
    /// 从 `start` 找仓库。数据目录优先用环境变量 `AIGIT_DIR`。
    pub fn discover(start: &Path) -> Result<Self> {
        let out = run(
            Command::new("git").current_dir(start).args([
                "rev-parse",
                "--path-format=absolute",
                "--git-common-dir",
            ]),
            None,
        )?;
        if out.code != 0 {
            return err(
                "not_a_repo",
                format!("{} 不在 git 仓库里：{}", start.display(), out.stderr.trim()),
            );
        }
        let common_dir = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim_end());
        let aigit_dir = match std::env::var_os("AIGIT_DIR") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => common_dir.join("aigit"),
        };
        let state_dir = aigit_dir.join("early");
        Ok(Self {
            common_dir,
            aigit_dir,
            state_dir,
        })
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new("git");
        c.arg("--git-dir")
            .arg(&self.common_dir)
            .args(["-c", "core.quotePath=false"])
            .current_dir(&self.common_dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE");
        c
    }

    /// 运行 git，退出码交给调用的人看。
    pub fn raw(&self, args: &[&str], input: Option<&[u8]>) -> Result<Out> {
        run(self.cmd().args(args), input)
    }

    /// 运行 git，退出码不是 0 就算出错。
    pub fn ok(&self, args: &[&str]) -> Result<String> {
        let out = self.raw(args, None)?;
        if out.code != 0 {
            return err(
                "git",
                format!("git {} 失败：{}", args.join(" "), out.stderr.trim()),
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// 主干现在的提交；还没有主干时是 `None`。
    pub fn main_commit(&self) -> Result<Option<String>> {
        let out = self.raw(&["rev-parse", "--verify", "-q", MAIN_REF], None)?;
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok((out.code == 0 && !s.is_empty()).then_some(s))
    }

    pub fn config_get(&self, key: &str) -> Result<Option<String>> {
        let out = self.raw(&["config", "--get", key], None)?;
        Ok((out.code == 0).then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()))
    }

    pub fn config_bool(&self, key: &str, default: bool) -> Result<bool> {
        let out = self.raw(&["config", "--type=bool", "--get", key], None)?;
        if out.code != 0 {
            return Ok(default);
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim() == "true")
    }

    pub fn config_get_all(&self, key: &str) -> Result<Vec<String>> {
        let out = self.raw(&["config", "--get-all", key], None)?;
        Ok(lines(&out.stdout))
    }

    /// `git config --get-regexp`，键和值成对给出。
    pub fn config_regexp(&self, regex: &str) -> Result<Vec<(String, String)>> {
        let out = self.raw(&["config", "--get-regexp", regex], None)?;
        Ok(lines(&out.stdout)
            .into_iter()
            .map(|l| match l.split_once(' ') {
                Some((k, v)) => (k.to_string(), v.to_string()),
                None => (l, String::new()),
            })
            .collect())
    }

    pub fn config_add(&self, key: &str, value: &str) -> Result<()> {
        self.ok(&["config", "--add", key, value]).map(|_| ())
    }

    pub fn config_unset_all(&self, key: &str, value_regex: &str) -> Result<()> {
        let out = self.raw(&["config", "--unset-all", key, value_regex], None)?;
        // 5：本来就没有这一项。
        if out.code != 0 && out.code != 5 {
            return err("git", format!("撤掉 {key} 失败：{}", out.stderr.trim()));
        }
        Ok(())
    }

    /// `base..tip` 的改动，不带上下文。
    pub fn diff(&self, base: &str, tip: &str) -> Result<String> {
        self.ok(&[
            "diff",
            "-U0",
            "--no-color",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            base,
            tip,
        ])
    }

    /// 提交里符合路径通配的文件。
    pub fn ls_files(&self, commit: &str, specs: &[String]) -> Result<Vec<String>> {
        // `ls-tree` 不认 `:(glob)`，用“空树到这个提交的 diff”列文件。
        let empty = self.raw(&["hash-object", "-t", "tree", "--stdin"], Some(b""))?;
        let empty = String::from_utf8_lossy(&empty.stdout).trim().to_string();
        let mut args = vec![
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            empty.as_str(),
            commit,
            "--",
        ];
        args.extend(specs.iter().map(String::as_str));
        let out = self.raw(&args, None)?;
        if out.code != 0 {
            return err(
                "git",
                format!("读 {commit} 的树失败：{}", out.stderr.trim()),
            );
        }
        Ok(out
            .stdout
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect())
    }

    /// 一次读出提交里几个文件的内容（二进制文件跳过）。
    pub fn read_files(&self, commit: &str, paths: &[String]) -> Result<Vec<(String, String)>> {
        if paths.is_empty() {
            return Ok(vec![]);
        }
        let mut input = Vec::new();
        for p in paths {
            writeln!(input, "{commit}:{p}")?;
        }
        let out = self.raw(&["cat-file", "--batch"], Some(&input))?;
        let mut res = Vec::new();
        let mut rest = &out.stdout[..];
        for p in paths {
            let Some(nl) = rest.iter().position(|b| *b == b'\n') else {
                break;
            };
            let header = String::from_utf8_lossy(&rest[..nl]).into_owned();
            rest = &rest[nl + 1..];
            let size: usize = match header.rsplit(' ').next().and_then(|s| s.parse().ok()) {
                Some(n) if !header.ends_with("missing") => n,
                _ => continue,
            };
            let body = &rest[..size.min(rest.len())];
            rest = &rest[(size + 1).min(rest.len())..];
            if !body.contains(&0) {
                res.push((p.clone(), String::from_utf8_lossy(body).into_owned()));
            }
        }
        Ok(res)
    }

    /// 这些名字里哪些在提交的整棵树里还出现（按整词比较，跳过二进制文件）。
    pub fn names_present(&self, commit: &str, names: &[&str]) -> Result<HashSet<String>> {
        if names.is_empty() {
            return Ok(HashSet::new());
        }
        std::fs::create_dir_all(&self.state_dir)?;
        let file = self
            .state_dir
            .join(format!("grep-{}.txt", std::process::id()));
        std::fs::write(&file, names.join("\n") + "\n")?;
        let file_arg = file.to_string_lossy().into_owned();
        let out = self.raw(
            &[
                "grep", "-o", "-h", "-w", "-I", "-F", "-f", &file_arg, commit,
            ],
            None,
        );
        let _ = std::fs::remove_file(&file);
        let out = out?;
        // 1：一个都没找到。
        if out.code > 1 {
            return err("git", format!("git grep 失败：{}", out.stderr.trim()));
        }
        Ok(lines(&out.stdout).into_iter().collect())
    }

    /// `from..to` 之间主干上最近一次动过 `needle`（或路径 `path`）的提交，和它的改动号。
    pub fn who_on_main(
        &self,
        from: &str,
        to: &str,
        needle: Option<&str>,
        path: Option<&str>,
    ) -> Result<Option<(String, Option<String>)>> {
        let range = format!("{from}..{to}");
        let s_arg = needle.map(|n| format!("-S{n}"));
        let mut args = vec![
            "log",
            "--first-parent",
            "--diff-merges=first-parent",
            "--no-patch",
            "-1",
            "--format=%H%x1f%(trailers:key=Aigit-Change,valueonly,separator=%x2c)",
        ];
        if let Some(s) = &s_arg {
            args.push(s);
        }
        args.push(&range);
        if let Some(p) = path {
            args.extend(["--", p]);
        }
        let out = self.raw(&args, None)?;
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text.lines().next().unwrap_or("").trim();
        if out.code != 0 || line.is_empty() {
            return Ok(None);
        }
        let (commit, change) = line.split_once('\x1f').unwrap_or((line, ""));
        let change = change.split(',').next().unwrap_or("").trim();
        Ok(Some((
            commit.to_string(),
            (!change.is_empty()).then(|| change.to_string()),
        )))
    }

    /// 主干第一父提交线，最新的在前，最多 `limit` 个，带落地的改动号和 `refs/notes/aigit` 的说明。
    pub fn main_log(&self, limit: usize) -> Result<Vec<MainCommit>> {
        if self.main_commit()?.is_none() {
            return Ok(vec![]);
        }
        let n = format!("-n{limit}");
        let text = self.ok(&[
            "log",
            "--first-parent",
            &n,
            "--notes=aigit",
            "--format=%H%x1f%ct%x1f%(trailers:key=Aigit-Change,valueonly,separator=%x2c)%x1f%N%x1e",
            MAIN_REF,
        ])?;
        Ok(text
            .split('\x1e')
            .filter_map(|rec| {
                let mut f = rec.trim_start_matches('\n').splitn(4, '\x1f');
                let commit = f.next()?.trim().to_string();
                if commit.is_empty() {
                    return None;
                }
                let time = f.next()?.trim().parse().unwrap_or(0);
                let change = f.next().unwrap_or("").split(',').next().unwrap_or("");
                let change = change.trim();
                Some(MainCommit {
                    commit,
                    time,
                    change: (!change.is_empty()).then(|| change.to_string()),
                    note: f.next().unwrap_or("").trim().to_string(),
                })
            })
            .collect())
    }
}

fn lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::to_string)
        .filter(|l| !l.is_empty())
        .collect()
}

fn run(cmd: &mut Command, input: Option<&[u8]>) -> Result<Out> {
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| EarlyError::new("git", format!("运行 git 失败：{e}")))?;
    let writer = input.map(|data| {
        let mut stdin = child.stdin.take().expect("piped stdin");
        let data = data.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        })
    });
    let output = child.wait_with_output()?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    Ok(Out {
        code: output.status.code().unwrap_or(-1),
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}
