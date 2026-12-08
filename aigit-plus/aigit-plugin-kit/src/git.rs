//! 跑 git：找仓库、跑命令、读写配置。各插件在这上面加自己要的查询。

use crate::{Error, Result, err, platform};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 主干：中心自己的引用。
pub const MAIN_REF: &str = "refs/aigit/main";

/// 会让 git 去别处找仓库的环境变量。插件跑 git 时一律去掉，只看给它的目录。
pub const LOCATION_VARS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// 一个仓库：git 的公共目录（配置在这里，各个工作目录共用）和 aigit 的数据目录。
#[derive(Debug, Clone)]
pub struct Git {
    pub common_dir: PathBuf,
    pub data_dir: PathBuf,
    /// 读配置时 git 出错（退出码 2 以上）报的错误码；`None`：当作没有配置。
    /// 默认 `config`，各插件照自己原来的错误码改。
    pub config_error: Option<&'static str>,
}

/// 一条 git 命令的结果。
pub struct Out {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Out {
    /// 标准输出，去掉末尾的空白。
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim_end().to_string()
    }

    /// 标准输出里以 NUL 分开的各项（空的不要）。
    pub fn records(&self) -> Vec<String> {
        let records = self.stdout.split(|&b| b == 0).filter(|r| !r.is_empty());
        records
            .map(|r| String::from_utf8_lossy(r).into_owned())
            .collect()
    }

    /// 退出码是 0 时的自己，不然报 `git` 错，说 `what` 失败了。
    pub fn checked(self, what: impl FnOnce() -> String) -> Result<Self> {
        if self.code != 0 {
            return err("git", format!("{} 失败：{}", what(), self.stderr.trim()));
        }
        Ok(self)
    }
}

/// 在 `cwd` 里跑 git，去掉指向别处仓库的环境变量。路径照原样给出，不转义。
pub fn command(cwd: &Path) -> Command {
    let mut cmd = Command::new(platform::git_program());
    cmd.args(["-c", "core.quotePath=false"]).current_dir(cwd);
    for var in LOCATION_VARS {
        cmd.env_remove(var);
    }
    cmd
}

/// 跑起来等它结束；`input` 写进它的标准输入。
pub fn output(cmd: &mut Command, input: Option<&[u8]>) -> Result<Out> {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = cmd
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::new("git", format!("无法启动 git：{e}")))?;
    // 另起一个线程写：输入和输出都大时，一边写一边读才不会互相等住。
    let writer = input.map(|data| {
        let mut stdin = child.stdin.take().expect("piped stdin");
        let data = data.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        })
    });
    let out = child.wait_with_output()?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    Ok(Out {
        code: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

impl Git {
    /// 从 `start` 找仓库。数据目录优先用环境变量 `AIGIT_DIR`。`keep_env`：环境里的
    /// `GIT_DIR` 这类照用（git 叫合并驱动时设了它，驱动运行的目录不一定在工作目录里）。
    pub fn discover(start: &Path, keep_env: bool) -> Result<Self> {
        let mut cmd = if keep_env {
            let mut cmd = Command::new(platform::git_program());
            cmd.current_dir(start);
            cmd
        } else {
            command(start)
        };
        cmd.args(["rev-parse", "--path-format=absolute", "--git-common-dir"]);
        let out = output(&mut cmd, None)?;
        if out.code != 0 {
            let text = format!("{} 不在 git 仓库里：{}", start.display(), out.stderr.trim());
            return err("not_a_repo", text);
        }
        let common_dir = PathBuf::from(out.text());
        let data_dir = match std::env::var_os("AIGIT_DIR") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => common_dir.join("aigit"),
        };
        Ok(Self {
            common_dir,
            data_dir,
            config_error: Some("config"),
        })
    }

    /// 在公共目录跑 git 的命令，还没加参数。
    pub fn command(&self) -> Command {
        let mut cmd = command(&self.common_dir);
        cmd.env("GIT_DIR", &self.common_dir);
        cmd
    }

    /// 跑一条 git，退出码交给调用的人看。
    pub fn run(&self, args: &[&str]) -> Result<Out> {
        self.run_input(args, None)
    }

    /// 跑一条 git，`input` 写进它的标准输入。
    pub fn run_input(&self, args: &[&str], input: Option<&[u8]>) -> Result<Out> {
        output(self.command().args(args), input)
    }

    /// 跑一条 git，退出码不是 0 就算出错。
    pub fn checked(&self, args: &[&str]) -> Result<Out> {
        self.run(args)?
            .checked(|| format!("git {}", args.join(" ")))
    }

    /// 跑一条 git，失败就报错，输出去掉末尾的空白。
    pub fn ok(&self, args: &[&str]) -> Result<String> {
        Ok(self.checked(args)?.text())
    }

    /// 认得出就给完整的提交号，不然 `None`。
    pub fn commit(&self, name: &str) -> Result<Option<String>> {
        let name = format!("{name}^{{commit}}");
        let out = self.run(&["rev-parse", "--verify", "--quiet", &name])?;
        let id = out.text();
        Ok((out.code == 0 && !id.is_empty()).then_some(id))
    }

    /// 主干现在的提交；还没有主干时是 `None`。
    pub fn main_commit(&self) -> Result<Option<String>> {
        self.commit(MAIN_REF)
    }

    /// git 配置里的一些值（`--get-all <键>` 或 `--get-regexp <式子>`），没有就是空的。
    fn config_records(&self, args: &[&str]) -> Result<Vec<String>> {
        let out = self.run(&[&["config", "--null"], args].concat())?;
        match (out.code, self.config_error) {
            (0, _) => Ok(out.records()),
            (_, Some(code)) if out.code != 1 => {
                let text = format!("读配置 {} 失败：{}", args[1], out.stderr.trim());
                err(code, text)
            }
            _ => Ok(vec![]),
        }
    }

    /// 一个配置项的所有值，没有就是空的。
    pub fn config_all(&self, key: &str) -> Result<Vec<String>> {
        self.config_records(&["--get-all", key])
    }

    /// 一个配置项的值（有几个取最后一个），没有就是 `None`。
    pub fn config(&self, key: &str) -> Result<Option<String>> {
        Ok(self.config_all(key)?.pop())
    }

    /// 键合得上式子的配置项：键（小写）和值，按配置里的顺序。
    pub fn config_regexp(&self, regex: &str) -> Result<Vec<(String, String)>> {
        let records = self.config_records(&["--get-regexp", regex])?;
        let pair = |rec: String| match rec.split_once('\n') {
            Some((key, val)) => (key.to_string(), val.to_string()),
            None => (rec, String::new()),
        };
        Ok(records.into_iter().map(pair).collect())
    }

    /// 一个是非的配置项，没有或认不出时是 `default`。
    pub fn config_bool(&self, key: &str, default: bool) -> Result<bool> {
        let out = self.run(&["config", "--type=bool", "--get", key])?;
        Ok(if out.code == 0 {
            out.text() == "true"
        } else {
            default
        })
    }

    /// 插件 `name` 登记在 `aigit.onEvent` 里没有。
    pub fn on_event(&self, name: &str) -> Result<bool> {
        let names = self.config_all("aigit.onEvent")?;
        Ok(names.iter().any(|n| n.trim() == name))
    }

    /// 把插件 `name` 登记到 `aigit.onEvent`（`on`）或撤掉，给出
    /// `{"ok", "installed", "changed"}`：`changed` 是改没改配置。
    pub fn set_on_event(&self, name: &str, on: bool) -> Result<serde_json::Value> {
        let changed = self.on_event(name)? != on;
        if changed && on {
            self.ok(&["config", "--add", "aigit.onEvent", name])?;
        } else if changed {
            let only = format!("^{name}$");
            self.ok(&["config", "--unset-all", "aigit.onEvent", &only])?;
        }
        Ok(serde_json::json!({"ok": true, "installed": on, "changed": changed}))
    }
}
