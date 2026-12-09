//! `aigit upstream at <改动> [--stdin] -- <aigit 参数…>`：在服务器上给一个改动所在的目录
//! 放一条 aigit 命令。目录在哪台机器，就放进那台机器的信箱；就在这台机器上就直接跑。
//! 只能放 aigit 的命令。

use crate::Result;
use crate::mail::MailBox;
use crate::run::Runner;
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::path::Path;

/// `--stdin` 透传的标准输入上限（4 MiB，与内核 hook 输出上限一致）。
pub const MAX_STDIN_BYTES: usize = 4 * 1024 * 1024;

pub fn at(git: &Git, change: &str, args: &[String]) -> Result<Value> {
    at_stdin(git, change, args, None)
}

pub fn at_stdin(git: &Git, change: &str, args: &[String], stdin: Option<&str>) -> Result<Value> {
    at_with_stdin(
        &Runner::new(&git.common_dir),
        &git.data_dir,
        change,
        args,
        stdin,
    )
}

/// 同 `at`，用给的 `run` 跑 aigit（`data_dir` 是服务器的数据目录，信箱在那里）。
pub fn at_with(run: &Runner, data_dir: &Path, change: &str, args: &[String]) -> Result<Value> {
    at_with_stdin(run, data_dir, change, args, None)
}

/// 同 `at_with`，并支持把可选标准输入透传给本机命令或存入远端信箱。
pub fn at_with_stdin(
    run: &Runner,
    data_dir: &Path,
    change: &str,
    args: &[String],
    stdin: Option<&str>,
) -> Result<Value> {
    if args.is_empty() {
        return crate::err(
            "usage",
            "要写在那个目录里运行的 aigit 参数：at <改动> -- <参数…>",
        );
    }
    if let Some(s) = stdin
        && s.len() > MAX_STDIN_BYTES
    {
        return crate::err(
            "usage",
            format!("标准输入超过上限（{} 字节）", MAX_STDIN_BYTES),
        );
    }
    let shown = run.request(&json!({"op": "show", "id": change}));
    let shown = crate::machine::checked(shown)?;
    let change = shown["change"]["id"].as_str().unwrap_or(change).to_string();
    let dir = &shown["dir"];
    let (Some(machine), Some(path)) = (dir["machine"].as_str(), dir["path"].as_str()) else {
        let text = format!("改动 {change} 没记着是从哪个目录交上来的，不知道送到哪里");
        return crate::err("dir_unknown", text);
    };
    match dir["gone"].as_bool() {
        // 就在这台机器上：直接跑，失败时按插件约定返回 `ok: false` + `error`/`message` + `data`。
        Some(false) => {
            let mut full = vec!["-C", path];
            full.extend(args.iter().map(String::as_str));
            let out = run
                .at(Path::new(path))
                .aigit_out(&full, stdin.map(str::as_bytes))?;
            let text = out.text();
            if out.code == 0 {
                return Ok(json!({
                    "ok": true, "ran": true, "machine": machine, "dir": path,
                    "code": 0, "output": text,
                }));
            }
            let child = serde_json::from_str::<Value>(text.trim())
                .ok()
                .filter(Value::is_object);
            let error = child
                .as_ref()
                .and_then(|v| v["error"].as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("command_failed");
            let stderr = out.stderr.trim();
            let message = child
                .as_ref()
                .and_then(|v| v["message"].as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if !stderr.is_empty() {
                        stderr.to_string()
                    } else if !text.is_empty() {
                        text.clone()
                    } else {
                        format!("在本机目录 {path} 运行 aigit 失败（退出码 {}）", out.code)
                    }
                });
            Ok(json!({
                "ok": false,
                "error": error,
                "message": message,
                "data": {
                    "ran": true,
                    "machine": machine,
                    "dir": path,
                    "code": out.code,
                    "output": text,
                    "stderr": stderr,
                    "child": child,
                },
                // 过渡兼容（2027-03-01 后可删）：旧调用方直接从顶层读 ran/machine/dir/code/output，
                // 新调用方统一读 data.*。
                "ran": true,
                "machine": machine,
                "dir": path,
                "code": out.code,
                "output": text,
            }))
        }
        Some(true) => crate::err("dir_gone", format!("改动 {change} 的目录 {path} 已经没了")),
        None => {
            let mb = MailBox::open(data_dir)?;
            let box_id = mb.box_id()?;
            let id = mb.put_with_stdin(machine, &change, path, args, stdin)?;
            Ok(json!({
                "ok": true,
                "ran": false,
                "mail": id,
                "mail_box": box_id,
                "machine": machine,
                "dir": path,
            }))
        }
    }
}
