//! 跑 `aigit` 子进程：统一清掉 git 仓库定位变量、带超时收集 JSON 回答。

use serde_json::Value;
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

    pub(crate) fn into_json(self) -> Fetched {
        if self.ok && self.value.is_object() && self.value["ok"] != false {
            return Ok(self.value);
        }
        let message = match self.message() {
            m if m.is_empty() => "退出码不是 0，没说原因".to_string(),
            m => m,
        };
        Err(format!("{}：{message}", self.what))
    }
}

/// 构造一条 `aigit` 子进程命令：清掉 git 仓库定位变量和 `AIGIT_DIR`。
pub fn aigit_command(cwd: &Path) -> Command {
    aigit_plugin_kit::aigit::command(cwd)
}

/// 跑一条 aigit（`args` 后面自己加 `--json`），最多等 `timeout`。
pub fn aigit_json(cwd: &Path, args: &[&str], timeout: Duration) -> Fetched {
    run_aigit(cwd, args, None, timeout)?.into_json()
}

/// 跑一条 aigit（`args` 后面自己加 `--json`），`input` 写进它的标准输入，最多等 `timeout`。
/// 没能跑起来、超时是 `Err`；跑完了不管成没成都是 `Ok`。
pub fn run_aigit(
    cwd: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    timeout: Duration,
) -> Result<Ran, String> {
    let mut cmd = aigit_command(cwd);
    // 单独问派工状态时需要 running，汇总模式只给警报。
    if args == ["dispatch", "status"] {
        cmd.env_remove("AIGIT_IN_PLUGIN_STATUS");
    } else if matches!(args, [_, "status", ..]) {
        cmd.env("AIGIT_IN_PLUGIN_STATUS", "1");
    }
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
) -> Result<aigit_plugin_kit::aigit::TellExec, String> {
    let mut cmd = aigit_command(cwd);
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
