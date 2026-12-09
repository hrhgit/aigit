//! 跑 aigit 和 git：在一个目录里、带上一些环境变量（测试用来关掉后台的处理程序）。

use crate::Result;
use aigit_plugin_kit::git::{self, Out};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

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
        for var in git::LOCATION_VARS {
            cmd.env_remove(var);
        }
        cmd.env_remove("AIGIT_DIR").env_remove("AIGIT_HOOK");
        self.with_envs(cmd)
    }

    /// 一条 aigit，`input` 写进标准输入。
    pub fn aigit_out(&self, args: &[&str], input: Option<&[u8]>) -> Result<Out> {
        git::output(&mut self.aigit_command(args), input)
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

/// 流式 `aigit request --stream` 中断的位置：区分“发出前流已死”和“发出后读回答时断”。
#[derive(Debug)]
pub enum StreamBreak {
    BeforeSend(String),
    AfterSend(String),
}

impl StreamBreak {
    pub fn into_message(self) -> String {
        match self {
            StreamBreak::BeforeSend(m) | StreamBreak::AfterSend(m) => m,
        }
    }
}

/// 一条开着的 `aigit request --stream` 子进程：原样返回内核 JSON 回答（保留 `ok: false`、
/// 精确 `error` 与 `data`，供 `serve` 透明转发），丢掉时关上标准输入并等待子进程退出。
pub struct RequestStream {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl RequestStream {
    pub fn open(run: &Runner) -> Result<Self> {
        let mut cmd = run.aigit_command(&["request", "--stream"]);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut child = cmd.spawn().map_err(|e| {
            crate::Error::new("aigit", format!("没能运行 aigit request --stream：{e}"))
        })?;
        let input = child.stdin.take().expect("piped stdin");
        let output = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(Self {
            child,
            input: Some(input),
            output,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// 写一句请求、读一行原始 JSON 回答。业务拒绝（`ok: false`）仍是 `Ok(v)`，不断流。
    pub fn raw_ask(&mut self, req: &Value) -> std::result::Result<Value, StreamBreak> {
        if let Ok(Some(status)) = self.child.try_wait() {
            return Err(StreamBreak::BeforeSend(format!(
                "aigit request --stream 已退出（{status}）"
            )));
        }
        let Some(input) = self.input.as_mut() else {
            return Err(StreamBreak::BeforeSend(
                "aigit request --stream 已经关闭".into(),
            ));
        };
        if let Err(e) = writeln!(input, "{req}").and_then(|_| input.flush()) {
            return Err(StreamBreak::BeforeSend(format!(
                "写入 aigit request --stream 失败：{e}"
            )));
        }
        let mut line = String::new();
        match self.output.read_line(&mut line) {
            Ok(0) => Err(StreamBreak::AfterSend(
                "aigit request --stream 提前结束了".into(),
            )),
            Ok(_) => match serde_json::from_str::<Value>(&line) {
                Ok(v) if v.is_object() => Ok(v),
                Ok(_) => Err(StreamBreak::AfterSend(
                    "aigit request --stream 返回的不是 JSON 对象".into(),
                )),
                Err(e) => Err(StreamBreak::AfterSend(format!(
                    "aigit request --stream 返回了非法 JSON：{e}"
                ))),
            },
            Err(e) => Err(StreamBreak::AfterSend(format!(
                "读取 aigit request --stream 失败：{e}"
            ))),
        }
    }
}

impl Drop for RequestStream {
    fn drop(&mut self) {
        drop(self.input.take());
        let _ = self.child.wait();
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
