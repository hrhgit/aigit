//! 网页上动手：落地、重试、取消、撤回、给某个目录挂一句话。
//!
//! 一个接口 `POST /api/do`，请求体 `{"op": …, …}`，一套规则：每种都只调现有的 aigit 命令，
//! 网页不另开后门；命令的回答原样放在 `answer` 里；排进落地队列的（落地、重试、撤回）照
//! `aigit land` 那样等到有结果，最多等 `WAIT`，还没结果就说还在队里，结果随事件推到页面。
//! 放不放行在 `guard` 里查过了；这里只认请求本身对不对，不对就报 `usage`，什么也不做。

use crate::fetch::{Ran, Source, run_aigit, run_aigit_raw};
use aigit_plugin_kit::aigit::{TellAction, TellOutcome, TellReq, TellTarget, send_tell_with};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 排进队的请求最多等多久出结果。
const WAIT: Duration = Duration::from_secs(120);
/// 一句话最长多少字。
const MAX_TEXT: usize = 4000;

/// 一次动手的结果：HTTP 状态码和回答。回答的字段固定：`ok`、`op`、`command`（跑的命令，
/// 给人看）、`answer`（命令的 JSON 回答，原样）、`entry`（排进队的请求最后的样子，没有是
/// `null`）、`pending`（等到时候还在队里）、`error`、`message`。
pub fn run(source: &Source, body: &[u8]) -> (u16, Value) {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v @ Value::Object(_)) => v,
        _ => {
            return usage(
                "",
                "请求体要是一个 JSON 对象，比如 {\"op\":\"land\",\"change\":…}",
            );
        }
    };
    let op = req["op"].as_str().unwrap_or("").to_string();
    if op == "tell" {
        return run_tell(source, &req);
    }
    if !matches!(
        op.as_str(),
        "land"
            | "retry"
            | "cancel"
            | "revert"
            | "card"
            | "card-stop"
            | "card-continue"
            | "card-say"
            | "card-move"
            | "message"
    ) {
        return usage(
            &op,
            "op 要是 land、retry、cancel、revert、tell、card、card-stop、card-continue、card-say、card-move、message 中的一个",
        );
    }
    let mut out = json!({
        "ok": false, "op": op, "command": null, "answer": null, "entry": null,
        "pending": false, "error": null, "message": null,
    });
    let planned = match op.as_str() {
        "land" => land(source, &req),
        "retry" | "cancel" => entry_op(&op, &req),
        "revert" => revert(&req),
        "card" => card(&req),
        "card-stop" | "card-continue" | "card-say" | "card-move" => {
            card_order(&op["card-".len()..], &req)
        }
        "message" => message(&req),
        _ => unreachable!(),
    };
    let plan = match planned {
        Ok(plan) => plan,
        Err(text) => return usage(&op, &text),
    };
    let cwd = &source.cwd;
    let args: Vec<&str> = plan.args.iter().map(String::as_str).collect();
    let input = plan.input.as_ref().map(|v| v.to_string().into_bytes());
    out["command"] = json!(plan.command);
    let ran = match run_aigit(cwd, &args, input.as_deref(), source.timeout) {
        Ok(ran) => ran,
        Err(e) => return failed(out, "aigit", e),
    };
    out["answer"] = ran.value.clone();
    if !succeeded(&ran) {
        let code = ran.value["error"].as_str().unwrap_or("failed").to_string();
        let mut message = ran.message();
        // `queue cancel` 没取消成时只给出请求现在的样子，不带话：照它的样子说。
        if let (true, Some(state)) = (message.is_empty(), ran.value["state"].as_str()) {
            message = format!("没做成：第 {} 号请求现在是 {state}", ran.value["entry"]);
            out["entry"] = ran.value.clone();
        } else if message.is_empty() {
            message = "退出码不是 0，没说原因".to_string();
        }
        return failed(out, &code, message);
    }
    if !plan.queued {
        if op.starts_with("card-") && ran.value["response"]["ok"] == false {
            let response = &ran.value["response"];
            let code = response["error"].as_str().unwrap_or("failed");
            let message = response["message"].as_str().unwrap_or("对方拒绝了操作");
            return failed(out, code, message.into());
        }
        out["ok"] = json!(true);
        out["message"] = ran.value["note"].clone();
        if ran.value["pending"] == true || ran.value["delivery"]["pending"] == true {
            out["pending"] = json!(true);
            if matches!(op.as_str(), "message" | "card-say") {
                out["message"] = json!("留言已保存在本机，等待同步");
            } else if op.starts_with("card-") {
                out["message"] = json!("请求已发出，等待对方回复");
            }
        }
        return (200, out);
    }
    let entry = entry_of(&ran.value);
    let entry = match wait(source, entry) {
        Ok(entry) => entry,
        Err((code, message)) => return failed(out, &code, message),
    };
    settle(out, entry)
}

/// 要跑的命令：参数（不含 `--json`）、标准输入、给人看的写法、会不会排进落地队列。
struct Plan {
    args: Vec<String>,
    input: Option<Value>,
    command: String,
    queued: bool,
}

impl Plan {
    fn new(args: Vec<String>, queued: bool) -> Self {
        let command = format!("aigit {}", args.join(" "));
        Self {
            args,
            input: None,
            command,
            queued,
        }
    }
}

fn usage(op: &str, text: &str) -> (u16, Value) {
    let out = json!({"ok": false, "op": op, "command": null, "answer": null, "entry": null,
        "pending": false, "error": "usage", "message": text});
    (400, out)
}

fn failed(mut out: Value, code: &str, message: String) -> (u16, Value) {
    out["error"] = json!(code);
    out["message"] = json!(message);
    (200, out)
}

/// 命令成没成：退出码 0，回答是 JSON，`ok` 不是 false。`queue cancel` 没取消成时退出码 1、
/// `ok` 却是 true：那也算没成。
fn succeeded(ran: &Ran) -> bool {
    ran.ok && ran.value.is_object() && ran.value["ok"] != false
}

/// 提交号、改动号：只认十六进制，不让它被当成命令的选项。
pub(crate) fn valid_id(s: &str) -> bool {
    (4..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn hex<'a>(req: &'a Value, key: &str) -> Result<&'a str, String> {
    match req[key].as_str() {
        Some(s) if valid_id(s) => Ok(s),
        _ => Err(format!("{key} 要是十六进制的号（4 到 64 个字）")),
    }
}

/// 落地一个改动的一个版本：和 `aigit land` 发的是同一个请求（`enqueue`），只是版本是页面上
/// 看到的那一版，不先在那个目录里 `sync`（那会动 agent 正在用的文件）。没给版本就是改动最新
/// 的一版。说明留空，和 `aigit land` 不带 `-m` 一样用改动的标题。
fn land(source: &Source, req: &Value) -> Result<Plan, String> {
    let change = hex(req, "change")?;
    let version = match req.get("version") {
        None | Some(Value::Null) => {
            let shown = run_aigit(&source.cwd, &["show", change], None, source.timeout)?;
            if !succeeded(&shown) {
                return Err(format!("没找到改动 {change}：{}", shown.message()));
            }
            let v = shown.value["version"]["commit"].as_str();
            v.ok_or_else(|| format!("改动 {change} 还没有版本"))?
                .to_string()
        }
        Some(_) => hex(req, "version")?.to_string(),
    };
    let input = json!({"protocol": 2, "op": "enqueue", "change": change, "version": version, "message": ""});
    let mut plan = Plan::new(vec!["request".into()], true);
    plan.command = format!("aigit request <<< '{input}'");
    plan.input = Some(input);
    Ok(plan)
}

/// `aigit queue retry <号>`、`aigit queue cancel <号>`。
fn entry_op(op: &str, req: &Value) -> Result<Plan, String> {
    let Some(entry) = req["entry"].as_i64().filter(|n| *n > 0) else {
        return Err("entry 要是排队请求的号（正整数）".to_string());
    };
    let args = vec!["queue".into(), op.into(), entry.to_string()];
    Ok(Plan::new(args, op == "retry"))
}

/// `aigit revert <落地提交> --no-wait`，再像它不带 `--no-wait` 时那样等结果。
fn revert(req: &Value) -> Result<Plan, String> {
    let landing = hex(req, "landing")?;
    let args = vec!["revert".into(), landing.into(), "--no-wait".into()];
    Ok(Plan::new(args, true))
}

/// `aigit card new --to …`：发一张任务卡，由指定的 agent 自动开工。
/// 值都写成 `--选项=值`，填什么都不会被当成别的选项。
fn card(req: &Value) -> Result<Plan, String> {
    let mut args = vec!["card".to_string(), "new".into(), "--by=web".into()];
    for (key, option, required) in [
        ("goal", "goal", true),
        ("to", "to", true),
        ("model", "model", true),
        ("effort", "effort", true),
        ("done_when", "done-when", false),
        ("on", "on", false),
    ] {
        let value = req[key].as_str().unwrap_or("").trim();
        if value.chars().count() > MAX_TEXT {
            return Err(format!("{key} 最多 {MAX_TEXT} 个字"));
        }
        if !value.is_empty() {
            args.push(format!("--{option}={value}"));
        } else if required {
            return Err(format!("要写明 {key}"));
        }
    }
    for bound in req["bounds"].as_array().into_iter().flatten() {
        let bound = bound.as_str().ok_or("bounds 要是文字的列表")?.trim();
        if bound.chars().count() > MAX_TEXT {
            return Err(format!("每条边界最多 {MAX_TEXT} 个字"));
        }
        if !bound.is_empty() {
            args.push(format!("--bound={bound}"));
        }
    }
    let files = parse_tell_paths(&req["files"]).map_err(|_| "files 要是文件路径的列表")?;
    args.extend(files.iter().map(|file| format!("--file={file}")));
    Ok(Plan::new(args, false))
}

fn required(req: &Value, key: &str) -> Result<String, String> {
    let text = req[key].as_str().unwrap_or_default().trim();
    if text.is_empty() || text.starts_with('-') || text.contains('\0') {
        return Err(format!("请填写有效的 {key}"));
    }
    Ok(text.into())
}

fn message(req: &Value) -> Result<Plan, String> {
    let to = required(req, "to")?;
    if !to.split_once('/').is_some_and(|(host, session)| {
        !host.is_empty() && !session.is_empty() && !session.contains('/')
    }) {
        return Err("接收者要写成宿主/会话号".into());
    }
    let mut args = vec![
        "message".into(),
        "send".into(),
        required(req, "on")?,
        required(req, "text")?,
        "--to-agent".into(),
        to,
    ];
    if !req["path"].is_null() {
        args.extend(["--path".into(), required(req, "path")?]);
    }
    match req["todo"] {
        Value::Bool(true) => args.push("--todo".into()),
        Value::Bool(false) | Value::Null => (),
        _ => return Err("todo 要是 true 或 false".into()),
    }
    Ok(Plan::new(args, false))
}

/// 继续时可以补充一句话，补话和换机器各走自己的命令。
fn card_order(verb: &str, req: &Value) -> Result<Plan, String> {
    let mut args = vec!["card".into(), verb.into(), hex(req, "card")?.into()];
    match verb {
        "say" => args.extend(["--text".into(), required(req, "text")?]),
        "move" => args.extend(["--on".into(), required(req, "on")?]),
        _ => (),
    }
    let say = req["say"].as_str().unwrap_or("").trim();
    if say.chars().count() > MAX_TEXT {
        return Err(format!("say 最多 {MAX_TEXT} 个字"));
    }
    if verb == "continue" && !say.is_empty() {
        args.push(format!("--say={say}"));
    }
    Ok(Plan::new(args, false))
}

/// 经 `aigit_plugin_kit::aigit::send_tell_with` 给本机目录或改动挂一句话：
/// - 传 `change` 时按改动定位本机目录走 `agent tell --paths-from -`；
/// - 传 `dir` 时核对目录在 `aigit dirs` 里再走本机 `agent tell --paths-from -`。
///
/// 每句话一个新键，不顶掉之前挂的。
fn run_tell(source: &Source, req: &Value) -> (u16, Value) {
    let text = req["text"].as_str().unwrap_or("").trim();
    if text.is_empty() || text.chars().count() > MAX_TEXT {
        return usage(
            "tell",
            &format!("text 要是一句话，不能是空的，最多 {MAX_TEXT} 个字"),
        );
    }
    let todo = req["todo"].as_bool().unwrap_or(true);
    let paths = match parse_tell_paths(&req["paths"]) {
        Ok(p) => p,
        Err(msg) => return usage("tell", &msg),
    };
    if !todo && paths.is_empty() {
        return usage(
            "tell",
            "知道就行的附注要挂在文件上（paths）；不挂文件的只能是要它办的事",
        );
    }
    let mut out = json!({
        "ok": false, "op": "tell", "command": null, "answer": null, "entry": null,
        "pending": false, "error": null, "message": null,
    });
    let target_choice = match parse_tell_target(source, req) {
        Ok(t) => t,
        Err(msg) => return usage("tell", &msg),
    };
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let key = format!("web-{ms}");
    let prefixed = format!("aigit-web：{text}");
    let target = match &target_choice {
        TellChoice::Change(id) => TellTarget::Change(id),
        TellChoice::LocalDir(dir) => TellTarget::LocalDir(dir),
    };
    let tell_req = TellReq {
        target,
        key: &key,
        action: TellAction::Say {
            to: match req.get("to") {
                None if !paths.is_empty() => aigit_plugin_kit::tell::TellRecipient::Writers,
                None => return usage("tell", "没有填写文件时，请指定接收者编号"),
                Some(Value::String(id)) if !id.trim().is_empty() => {
                    aigit_plugin_kit::tell::TellRecipient::Id(id.trim())
                }
                _ => return usage("tell", "请填写接收者编号"),
            },
            text: &prefixed,
            todo,
            paths: &paths,
            version: None,
            main: None,
        },
    };
    let report = send_tell_with(&source.cwd, &tell_req, |cwd, args, input| {
        run_aigit_raw(cwd, args, input, source.timeout)
    });
    out["command"] = json!(report.command);
    out["answer"] = report.answer;
    match report.outcome {
        TellOutcome::Delivered { .. } => {
            out["ok"] = json!(true);
            (200, out)
        }
        other => tell_failure(out, other),
    }
}

fn tell_failure(out: Value, other: TellOutcome) -> (u16, Value) {
    let code = out["answer"]["error"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match &other {
            TellOutcome::Failed { code, .. } => code.clone(),
            _ => other.held_reason().unwrap_or("failed").to_string(),
        });
    let message = out["answer"]["message"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match other {
            TellOutcome::Failed { message, .. } => message,
            TellOutcome::NoAgent => {
                "没有找到程序 aigit-agent（可把插件所在目录加进 aigit.pluginPath：git config --add aigit.pluginPath <目录>，立即生效、不用重启服务）".to_string()
            }
            TellOutcome::NoPaths => {
                "知道就行的附注要挂在文件上（paths）；不挂文件的只能是要它办的事".to_string()
            }
            TellOutcome::DirGone => "改动对应的工作目录已经没了".to_string(),
            TellOutcome::DirRemote => "改动对应的工作目录在别的机器上，本机无法送达".to_string(),
            TellOutcome::DirUnknown => "没找到这个改动的工作目录".to_string(),
            TellOutcome::Delivered { .. } => unreachable!(),
        });
    failed(out, &code, message)
}

enum TellChoice {
    Change(String),
    LocalDir(String),
}

fn parse_tell_target(source: &Source, req: &Value) -> Result<TellChoice, String> {
    if req.get("change").is_some_and(|v| !v.is_null()) {
        return Ok(TellChoice::Change(hex(req, "change")?.to_string()));
    }
    let dir = req["dir"].as_str().unwrap_or("");
    let listed = run_aigit(&source.cwd, &["dirs"], None, source.timeout)?;
    if !succeeded(&listed) {
        return Err(format!("没能列出工作目录：{}", listed.message()));
    }
    let dirs = listed.value["dirs"].as_array().cloned().unwrap_or_default();
    if dir.is_empty() || !dirs.iter().any(|d| d["dir"] == dir) {
        return Err(format!(
            "{dir} 不是这台机器上用着 aigit 的工作目录（aigit dirs 里没有）"
        ));
    }
    Ok(TellChoice::LocalDir(dir.to_string()))
}

fn parse_tell_paths(value: &Value) -> Result<Vec<String>, String> {
    match value {
        Value::Null => Ok(vec![]),
        Value::Array(list) => list
            .iter()
            .map(|p| p.as_str().map(str::trim).filter(|p| !p.is_empty()))
            .collect::<Option<Vec<&str>>>()
            .ok_or_else(|| "paths 要是文件路径的列表".to_string())
            .map(|v| v.into_iter().map(str::to_string).collect()),
        _ => Err("paths 要是文件路径的列表".to_string()),
    }
}

/// 命令回答里的排队请求：`aigit request` 的 `enqueue` 和 `queue retry` 回答就是它，
/// `revert --no-wait` 的在 `entry` 下面。
fn entry_of(answer: &Value) -> Value {
    match &answer["entry"] {
        Value::Object(_) => answer["entry"].clone(),
        _ => answer.clone(),
    }
}

/// 经 `aigit queue wait --json` 等排进队的请求出结果（已经结束的也会立刻读出命令行形状），
/// 最多等 `WAIT`；让等与不等两条路径回给页面的 `entry` 始终是同一种命令行形状。
fn wait(source: &Source, entry: Value) -> Result<Value, (String, String)> {
    let Some(id) = entry["entry"].as_i64() else {
        return Ok(entry);
    };
    let (_, said) = aigit_plugin_kit::center::queue_wait(&source.cwd, id, WAIT.as_secs(), false)
        .map_err(|e| (e.code.into_owned(), e.message))?;
    if let Some(found) = waited_entry(&said) {
        return Ok(found);
    }
    let code = said["error"].as_str().unwrap_or("aigit").to_string();
    let msg = said["message"]
        .as_str()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or("aigit queue wait 没有给出队列条目")
        .to_string();
    Err((code, msg))
}

/// `aigit queue wait --json` 回答里条目所在位置：0/2/3 在 `entry`，1（被拒、取消）在 `data.entry`。
fn waited_entry(said: &Value) -> Option<Value> {
    [&said["entry"], &said["data"]["entry"]]
        .into_iter()
        .find(|v| v.is_object())
        .cloned()
}

/// 排进队的请求的结果：落了（或者主干已经有了）算成；hook 说还要等也算命令成了，只是还没
/// 落；被拒、取消算没成，原因照内核给的说。
fn settle(mut out: Value, entry: Value) -> (u16, Value) {
    let state = entry["state"].as_str().unwrap_or("").to_string();
    out["entry"] = entry.clone();
    let detail = |key: &str| entry["detail"][key].as_str().unwrap_or("").to_string();
    let message = match state.as_str() {
        "landed" => "落地了".to_string(),
        "noop" => "主干上已经是这个内容，不用再落".to_string(),
        "waiting" => format!("hook 说还要等：{}", detail("message")),
        "queued" => {
            out["pending"] = json!(true);
            format!(
                "等了 {} 秒还在队里（{state}），结果会随事件推到页面",
                WAIT.as_secs()
            )
        }
        "canceled" => "被取消了".to_string(),
        _ => match entry["reason"].as_str().unwrap_or("") {
            "conflict" => "被拒：和主干冲突".to_string(),
            "hook" => format!("被拒：hook 不放行。{}", detail("message")),
            "missing" => "被拒：主干上已经没有要撤回的那个提交了".to_string(),
            "error" => format!("被拒：处理时出错（{}）", detail("message")),
            other => format!("被拒：{other}"),
        },
    };
    let ok = matches!(state.as_str(), "landed" | "noop" | "waiting" | "queued");
    out["ok"] = json!(ok);
    if !ok {
        out["error"] = json!(if state == "canceled" {
            "canceled"
        } else {
            "rejected"
        });
    }
    out["message"] = json!(message);
    (200, out)
}

#[cfg(test)]
mod tests {
    use super::{entry_of, settle};
    use serde_json::json;

    #[test]
    fn the_outcome_of_a_queued_request_is_said_as_the_kernel_says_it() {
        let base = json!({"ok": false, "error": null, "message": null, "pending": false});
        let (_, out) = settle(base.clone(), json!({"entry": 3, "state": "landed"}));
        assert_eq!(out["ok"], true);
        let rejected = json!({"entry": 3, "state": "rejected", "reason": "hook",
            "detail": {"message": "测试没过"}});
        let (_, out) = settle(base.clone(), rejected);
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"], "rejected");
        assert!(out["message"].as_str().unwrap().starts_with("被拒："));
        assert!(out["message"].as_str().unwrap().contains("测试没过"));
        assert!(
            !out["message"]
                .as_str()
                .unwrap()
                .contains("aigit.pluginPath")
        );

        // 内核在找不到插件时已自带 aigit.pluginPath 提示；`settle` 直接透传，不解析原话也不重复追加。
        let already_hinted = json!({"entry": 3, "state": "rejected", "reason": "hook",
            "detail": {"message": "aigit-gate：没有找到程序 aigit-gate；若它不在 PATH 里，可把所在目录加进 aigit.pluginPath：git config --add aigit.pluginPath <目录>（配置 aigit.preLand 里登记了 gate）"}});
        let (_, out2) = settle(base.clone(), already_hinted);
        assert_eq!(out2["ok"], false);
        assert_eq!(out2["error"], "rejected");
        let msg2 = out2["message"].as_str().unwrap();
        assert!(msg2.contains("没有找到程序 aigit-gate"), "{msg2}");
        assert_eq!(
            msg2.matches("git config --add aigit.pluginPath").count(),
            1,
            "{msg2}"
        );
        let waiting = json!({"entry": 3, "state": "waiting", "detail": {"message": "等人工确认"}});
        let (_, out) = settle(base.clone(), waiting);
        assert_eq!(out["ok"], true);
        assert_eq!(out["message"], "hook 说还要等：等人工确认");
        let (_, out) = settle(base, json!({"entry": 3, "state": "queued"}));
        assert_eq!(
            (out["ok"].clone(), out["pending"].clone()),
            (json!(true), json!(true))
        );
        let wrapped = json!({"entry": {"entry": 4, "state": "queued"}});
        assert_eq!(entry_of(&wrapped)["entry"], 4);
        assert_eq!(
            entry_of(&json!({"entry": 5, "state": "queued"}))["entry"],
            5
        );
    }
}
