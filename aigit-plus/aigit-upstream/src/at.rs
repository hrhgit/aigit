//! `aigit upstream at <改动> [--stdin] -- <aigit 参数…>` 及结构化入口
//! `aigit upstream at --input-json --json`：在服务器上给一个改动所在的目录放一条 aigit 命令。
//! 目录在哪台机器，就放进那台机器的信箱；就在这台机器上就直接跑。只能放 aigit 的命令。

use crate::Result;
use crate::config::Config;
use crate::mail::MailBox;
use crate::role::{self, Need};
use crate::run::Runner;
use aigit_plugin_kit::aigit::{Side, parse_change_side};
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::path::Path;

/// `--stdin` 透传的标准输入上限（4 MiB，与内核 hook 输出上限一致）。
pub const MAX_STDIN_BYTES: usize = 4 * 1024 * 1024;

/// 在指定本机工作目录里运行 `aigit -C <path> <args...>` 的统一结果（不截断输出）。
///
/// stdout 去掉首尾空白后为带布尔 `ok` 的 JSON 对象时按 `ok` 判成败，否则按进程退出码；
/// 判为失败而进程退出码为 0 时规范为退出码 1，判为成功时规范为 0。
pub(crate) struct DirCommandOut {
    pub code: i32,
    pub output: String,
    pub stderr: String,
    pub child: Option<Value>,
}

/// 在本机工作目录 `path` 里运行 `aigit -C <path> <args...>`（`at` 本机执行与远端信箱执行共用这一处）。
pub(crate) fn run_aigit_in_dir(
    run: &Runner,
    path: &str,
    args: &[String],
    stdin: Option<&str>,
) -> Result<DirCommandOut> {
    let mut full = vec!["-C", path];
    full.extend(args.iter().map(String::as_str));
    let out = run
        .at(Path::new(path))
        .aigit_out(&full, stdin.map(str::as_bytes))?;
    let output = out.text();
    let child = serde_json::from_str::<Value>(output.trim())
        .ok()
        .filter(Value::is_object);
    let succeeded = child
        .as_ref()
        .and_then(|v| v.get("ok").and_then(Value::as_bool))
        .unwrap_or(out.code == 0);
    let code = if succeeded {
        0
    } else if out.code != 0 {
        out.code
    } else {
        1
    };
    Ok(DirCommandOut {
        code,
        output,
        stderr: out.stderr,
        child,
    })
}

pub fn at(git: &Git, change: &str, args: &[String]) -> Result<Value> {
    at_stdin(git, change, args, None)
}

pub fn at_stdin(git: &Git, change: &str, args: &[String], stdin: Option<&str>) -> Result<Value> {
    let cfg = Config::load(git)?;
    at_stdin_with_config(git, &cfg, change, args, stdin)
}

/// 同 [`at_stdin`]，复用单次读出的配置快照并做统一角色把关（非服务器仓绝不建 `mail.db`）。
pub fn at_stdin_with_config(
    git: &Git,
    cfg: &Config,
    change: &str,
    args: &[String],
    stdin: Option<&str>,
) -> Result<Value> {
    at_with_checked(
        &Runner::new(&git.common_dir),
        &git.data_dir,
        Some(cfg),
        change,
        args,
        stdin,
        None,
        None,
    )
}

/// 供 `aigit-plugin-kit::tell` 使用的结构化 JSON 入口：从标准输入读取
/// `{"change": ..., "args": [...], "stdin": ..., "meta": {...}, "machine": ..., "dir": ...}`。
/// 若同时提供已查好的 `machine` 与 `dir`，直接放进信箱，不再二次向中心发 `op:"show"`。
pub fn at_json_input(git: &Git, raw: &str) -> Result<Value> {
    let cfg = Config::load(git)?;
    at_json_input_with_config(git, &cfg, raw)
}

/// 同 [`at_json_input`]，复用单次读出的配置快照并做统一角色把关。
pub fn at_json_input_with_config(git: &Git, cfg: &Config, raw: &str) -> Result<Value> {
    role::check(cfg, Need::Any)?;
    let req: Value = serde_json::from_str(raw)
        .map_err(|e| crate::Error::new("usage", format!("at --input-json 不是合法 JSON：{e}")))?;
    let Some(change) = req["change"].as_str().filter(|s| !s.is_empty()) else {
        return crate::err("usage", "at --input-json 缺少字段 change");
    };
    let Some(args_arr) = req["args"].as_array() else {
        return crate::err("usage", "at --input-json 缺少字符串数组字段 args");
    };
    let mut args = Vec::with_capacity(args_arr.len());
    for item in args_arr {
        let Some(s) = item.as_str() else {
            return crate::err("usage", "at --input-json 的 args 必须全部是字符串");
        };
        args.push(s.to_string());
    }
    let stdin = match req.get("stdin") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return crate::err("usage", "at --input-json 的 stdin 必须是字符串或 null"),
    };
    let meta = req.get("meta").filter(|v| !v.is_null());
    if let Some(m) = meta
        && !m.is_object()
    {
        return crate::err("usage", "at --input-json 的 meta 必须是 JSON 对象或 null");
    }
    let remote_hint = parse_remote_hint(&req)?;
    at_with_checked(
        &Runner::new(&git.common_dir),
        &git.data_dir,
        Some(cfg),
        change,
        &args,
        stdin,
        meta,
        remote_hint,
    )
}

fn parse_remote_hint(req: &Value) -> Result<Option<(&str, &str)>> {
    let machine = match req.get("machine") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
        Some(_) => {
            return crate::err(
                "usage",
                "at --input-json 的 machine 必须是非空字符串或 null",
            );
        }
    };
    let dir = match req.get("dir") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
        Some(_) => return crate::err("usage", "at --input-json 的 dir 必须是非空字符串或 null"),
    };
    match (machine, dir) {
        (Some(m), Some(d)) => Ok(Some((m, d))),
        (None, None) => Ok(None),
        _ => crate::err("usage", "at --input-json 的 machine 与 dir 必须同时提供"),
    }
}

/// 同 `at`，用给的 `run` 跑 aigit（`data_dir` 是服务器的数据目录，信箱在那里）。
pub fn at_with(run: &Runner, data_dir: &Path, change: &str, args: &[String]) -> Result<Value> {
    at_with_checked(run, data_dir, None, change, args, None, None, None)
}

/// 同 `at_with`，并支持把可选标准输入透传给本机命令或存入远端信箱。
pub fn at_with_stdin(
    run: &Runner,
    data_dir: &Path,
    change: &str,
    args: &[String],
    stdin: Option<&str>,
) -> Result<Value> {
    at_with_checked(run, data_dir, None, change, args, stdin, None, None)
}

/// 完整入口：支持透传 `stdin` 与结构化 `meta`（存入远端信箱供 `mail show` 返回）。
pub fn at_with_full(
    run: &Runner,
    data_dir: &Path,
    change: &str,
    args: &[String],
    stdin: Option<&str>,
    meta: Option<&Value>,
) -> Result<Value> {
    at_with_checked(run, data_dir, None, change, args, stdin, meta, None)
}

#[allow(clippy::too_many_arguments)]
fn at_with_checked(
    run: &Runner,
    data_dir: &Path,
    cfg: Option<&Config>,
    change: &str,
    args: &[String],
    stdin: Option<&str>,
    meta: Option<&Value>,
    remote_hint: Option<(&str, &str)>,
) -> Result<Value> {
    if let Some(cfg) = cfg {
        role::check(cfg, Need::Any)?;
    }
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
    if let Some((machine, path)) = remote_hint {
        return queue_remote_mail(data_dir, cfg, change, machine, path, args, stdin, meta);
    }
    let shown = run.request(&json!({"op": "show", "id": change}));
    let shown = crate::machine::checked(shown)?;
    let change = shown["change"]["id"].as_str().unwrap_or(change).to_string();
    let dir = &shown["dir"];
    match parse_change_side(dir) {
        Ok(Side::Here(path)) => {
            if !Path::new(&path).is_dir() {
                return crate::err("dir_gone", format!("改动 {change} 的目录 {path} 已经没了"));
            }
            let machine = dir["machine"].as_str().unwrap_or("");
            run_local_at(run, machine, &path, args, stdin)
        }
        Ok(Side::Remote { machine, path }) => {
            queue_remote_mail(data_dir, cfg, &change, &machine, &path, args, stdin, meta)
        }
        Err("dir_gone") => {
            let path = dir["path"].as_str().unwrap_or("");
            crate::err("dir_gone", format!("改动 {change} 的目录 {path} 已经没了"))
        }
        Err(_) => {
            let text = format!("改动 {change} 没记着是从哪个目录交上来的，不知道送到哪里");
            crate::err("dir_unknown", text)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn queue_remote_mail(
    data_dir: &Path,
    cfg: Option<&Config>,
    change: &str,
    machine: &str,
    path: &str,
    args: &[String],
    stdin: Option<&str>,
    meta: Option<&Value>,
) -> Result<Value> {
    if let Some(cfg) = cfg {
        role::check(cfg, Need::ServerOnly)?;
    }
    let mb = MailBox::open(data_dir)?;
    let box_id = mb.box_id()?;
    let id = mb.put_full(machine, change, path, args, stdin, meta)?;
    let mut out = json!({
        "ok": true,
        "ran": false,
        "id": id,
        "mail_box": box_id,
        "machine": machine,
        "dir": path,
    });
    crate::compat::add_legacy_mail_id_field(&mut out, id);
    Ok(out)
}

fn run_local_at(
    run: &Runner,
    machine: &str,
    path: &str,
    args: &[String],
    stdin: Option<&str>,
) -> Result<Value> {
    let res = run_aigit_in_dir(run, path, args, stdin)?;
    if res.code == 0 {
        return Ok(json!({
            "ok": true, "ran": true, "machine": machine, "dir": path,
            "code": 0, "output": res.output,
        }));
    }
    let error = res
        .child
        .as_ref()
        .and_then(|v| v["error"].as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("command_failed");
    let stderr = res.stderr.trim();
    let message = res
        .child
        .as_ref()
        .and_then(|v| v["message"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if !stderr.is_empty() {
                stderr.to_string()
            } else if !res.output.is_empty() {
                res.output.clone()
            } else {
                format!("在本机目录 {path} 运行 aigit 失败（退出码 {}）", res.code)
            }
        });
    let mut data = json!({
        "ran": true,
        "error": error,
        "machine": machine,
        "dir": path,
        "code": res.code,
        "output": res.output,
        "stderr": stderr,
        "child": res.child,
    });
    if let Some(plugin_name) = res
        .child
        .as_ref()
        .and_then(|v| v["data"]["name"].as_str())
        .filter(|s| !s.is_empty())
    {
        data["name"] = json!(plugin_name);
    }
    let mut failed = json!({
        "ok": false,
        "error": error,
        "message": message,
        "data": data,
    });
    crate::compat::add_legacy_at_failure_fields(&mut failed, machine, path, res.code, &res.output);
    Ok(failed)
}
