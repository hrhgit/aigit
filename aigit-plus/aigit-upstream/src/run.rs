//! 跑 aigit 和 git：在一个目录里、带上一些环境变量（测试用来关掉后台的处理程序）。

use crate::Result;
use aigit_plugin_kit::git::{self, Out};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 在某个目录里跑 aigit 和 git。
#[derive(Debug, Clone)]
pub struct Runner {
    pub cwd: PathBuf,
    pub envs: Vec<(String, String)>,
    /// 要跑的 aigit；`None` 是 `AIGIT_EXE` 或 PATH 上的那个。
    pub exe: Option<std::ffi::OsString>,
}

impl Runner {
    /// 同样的设置，换一个目录。
    pub fn at(&self, cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            ..self.clone()
        }
    }

    pub fn new(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            envs: vec![],
            exe: None,
        }
    }

    fn with_envs(&self, mut cmd: Command) -> Command {
        for (k, v) in &self.envs {
            cmd.env(k, v);
        }
        cmd
    }

    /// 构造运行 aigit 的 `Command`（清掉会带偏仓库位置的环境）。
    pub fn aigit_command(&self, args: &[&str]) -> Command {
        let exe = self
            .exe
            .clone()
            .unwrap_or_else(aigit_plugin_kit::aigit::exe);
        let mut cmd = Command::new(exe);
        cmd.args(args).current_dir(&self.cwd);
        aigit_plugin_kit::aigit::clear_detached_env(&mut cmd);
        self.with_envs(cmd)
    }

    /// 一条 aigit，`input` 写进标准输入。启动失败时按 `"aigit"` 错误码报告实际程序名。
    pub fn aigit_out(&self, args: &[&str], input: Option<&[u8]>) -> Result<Out> {
        let mut cmd = self.aigit_command(args);
        let program = cmd.get_program().to_string_lossy().into_owned();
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
            .map_err(|e| crate::Error::new("aigit", format!("无法启动 {program}：{e}")))?;
        let writer = input.map(|data| {
            let mut pipe = child.stdin.take().expect("piped stdin");
            let data = data.to_vec();
            std::thread::spawn(move || {
                let _ = pipe.write_all(&data);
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

    /// 一条 aigit 的 JSON 回答。没能运行或者答的不是 JSON 时，自己写一个出错的回答。
    pub fn aigit(&self, args: &[&str]) -> Value {
        match self.aigit_out(args, None) {
            Ok(out) => parse(&out),
            Err(e) => e.to_json(),
        }
    }

    /// `aigit request`：把请求原样交给中心。
    pub fn request(&self, req: &Value) -> Value {
        match self.aigit_out(&["request"], Some(req.to_string().as_bytes())) {
            Ok(out) => parse(&out),
            Err(e) => e.to_json(),
        }
    }

    /// 一条 git。
    pub fn git(&self, args: &[&str]) -> Result<Out> {
        let mut cmd = git::command(&self.cwd);
        cmd.args(args);
        git::output(&mut self.with_envs(cmd), None)
    }

    /// 一条 git，失败算出错，输出去掉末尾空白。
    pub fn git_ok(&self, args: &[&str]) -> Result<String> {
        Ok(self
            .git(args)?
            .checked(|| format!("git {}", args.join(" ")))?
            .text())
    }

    /// 认得出就给提交号。
    pub fn rev(&self, name: &str) -> Result<Option<String>> {
        let spec = format!("{name}^{{commit}}");
        let out = self.git(&["rev-parse", "--verify", "--quiet", &spec])?;
        Ok((out.code == 0)
            .then(|| out.text())
            .filter(|s| !s.is_empty()))
    }

    /// `a` 在不在 `b` 的历史里（`a` 是 `b` 也算）。
    pub fn is_ancestor(&self, a: &str, b: &str) -> Result<bool> {
        let out = self.git(&["merge-base", "--is-ancestor", a, b])?;
        match out.code {
            0 => Ok(true),
            1 => Ok(false),
            _ => crate::err("git", format!("git merge-base 失败：{}", out.stderr.trim())),
        }
    }
}

/// aigit 的输出读成 JSON；读不出来时说出它的标准错误。
fn parse(out: &Out) -> Value {
    match serde_json::from_slice::<Value>(&out.stdout) {
        Ok(v) if v.is_object() => v,
        _ => json!({
            "ok": false, "error": "aigit",
            "message": format!("aigit 没有给出 JSON（退出码 {}）：{}", out.code, out.stderr.trim()),
            "data": null,
        }),
    }
}
