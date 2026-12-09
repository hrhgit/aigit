//! 跑 `aigit` 子进程：统一清掉 git 仓库定位变量、按需覆写 `PATH`、带超时收集 JSON 回答。

use serde_json::Value;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 一条命令的结果：读成的 JSON，或者出错的那句话。
pub type Fetched = Result<Value, String>;

/// 一条 aigit 命令跑完的样子：退出码是不是 0、读成的 JSON（不是 JSON 是 `null`）、标准错误。
pub struct Ran {
    pub what: String,
    pub ok: bool,
    pub value: Value,
    pub stderr: String,
}

impl Ran {
    /// 没成时的那句话：命令自己的 `message`，没有就是标准错误。
    pub fn message(&self) -> String {
        if let Some(m) = self.value["message"]
            .as_str()
            .filter(|m| !m.trim().is_empty())
        {
            return m.to_string();
        }
        match self.stderr.trim() {
            "" if self.value.is_object() => String::new(),
            "" => "输出不是 JSON".to_string(),
            err => err.to_string(),
        }
    }
}

/// 构造一条 `aigit` 子进程命令：清掉 git 仓库定位变量和 `AIGIT_DIR`，配了 `path_env` 就覆盖 `PATH`。
pub fn aigit_command(cwd: &Path, path_env: Option<&OsStr>) -> Command {
    let mut cmd = aigit_plugin_kit::aigit::command(cwd);
    if let Some(path) = path_env {
        cmd.env("PATH", path);
    }
    cmd
}

/// 跑一条 aigit（`args` 后面自己加 `--json`），最多等 `timeout`。
pub fn aigit_json(
    cwd: &Path,
    args: &[&str],
    timeout: Duration,
    path_env: Option<&OsStr>,
) -> Fetched {
    let ran = run_aigit(cwd, args, None, timeout, path_env)?;
    if ran.ok && ran.value.is_object() && ran.value["ok"] != false {
        return Ok(ran.value);
    }
    let message = match ran.message() {
        m if m.is_empty() => "退出码不是 0，没说原因".to_string(),
        m => m,
    };
    Err(format!("{}：{message}", ran.what))
}

/// 跑一条 aigit（`args` 后面自己加 `--json`），`input` 写进它的标准输入，最多等 `timeout`。
/// 没能跑起来、超时是 `Err`；跑完了不管成没成都是 `Ok`。
pub fn run_aigit(
    cwd: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    timeout: Duration,
    path_env: Option<&OsStr>,
) -> Result<Ran, String> {
    let mut cmd = aigit_command(cwd, path_env);
    cmd.args(args).arg("--json");
    let what = format!("aigit {}", args.join(" "));
    let (ok, stdout, stderr) =
        run_timed(&mut cmd, input, timeout).map_err(|e| format!("{what}：{e}"))?;
    Ok(Ran {
        what,
        ok,
        value: serde_json::from_slice(&stdout).unwrap_or(Value::Null),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

/// 跑一条原样参数的 aigit（不额外拼接 `--json`，供 `aigit_plugin_kit::aigit::send_tell_with` 等使用）。
pub fn run_aigit_raw(
    cwd: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    timeout: Duration,
    path_env: Option<&OsStr>,
) -> Result<aigit_plugin_kit::aigit::TellExec, String> {
    let mut cmd = aigit_command(cwd, path_env);
    cmd.args(args);
    let what = format!("aigit {}", args.join(" "));
    let (ok, stdout, stderr) =
        run_timed(&mut cmd, input, timeout).map_err(|e| format!("{what}：{e}"))?;
    Ok(aigit_plugin_kit::aigit::TellExec {
        ok,
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

/// 跑起来，最多等 `timeout`，过了就杀掉。退出码是不是 0、标准输出、标准错误。
fn run_timed(
    cmd: &mut Command,
    input: Option<&[u8]>,
    timeout: Duration,
) -> Result<(bool, Vec<u8>, Vec<u8>), String> {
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
        .map_err(|e| format!("没能运行：{e}"))?;
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = vec![];
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = read(child.stdout.take().map(|p| Box::new(p) as _));
    let err = read(child.stderr.take().map(|p| Box::new(p) as _));
    let writer = if let (Some(input), Some(mut pipe)) = (input, child.stdin.take()) {
        let data = input.to_vec();
        Some(std::thread::spawn(move || {
            let _ = pipe.write_all(&data);
        }))
    } else {
        None
    };
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(w) = writer {
                    let _ = w.join();
                }
                return Err(format!("超过 {} 秒没结束，停掉了", timeout.as_secs()));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    if let Some(w) = writer {
        let _ = w.join();
    }
    let stdout = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    Ok((status.success(), stdout, stderr))
}
