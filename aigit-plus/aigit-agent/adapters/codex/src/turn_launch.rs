//! A private app-server runs one turn in the dispatch process group.
use aigit_host_kit::launch::{LaunchError, LaunchRequest, Speed, is_session_uuid, report};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
};

type Result<T> = std::result::Result<T, LaunchError>;

fn protocol(message: impl Into<String>) -> LaunchError {
    LaunchError::new("launch_protocol", message)
}

pub(super) fn run() -> Result<()> {
    let mut args = std::env::args().skip(2);
    let program = args.next().ok_or_else(|| protocol("缺少 Codex 程序"))?;
    let frame = args.next().ok_or_else(|| protocol("缺少启动请求"))?;
    let request: LaunchRequest =
        serde_json::from_str(&frame).map_err(|e| protocol(e.to_string()))?;
    if !request.unattended
        || request.prompt.is_none()
        || args.next().is_some()
        || request
            .session
            .as_deref()
            .is_some_and(|s| !is_session_uuid(s))
    {
        return Err(protocol("需要完整的无人值守启动请求"));
    }
    let cwd = std::env::current_dir().map_err(|e| protocol(e.to_string()))?;
    let mut facts = json!({"protocol":1,"host":"codex","confirmed":false});
    let result = run_server(&program, &request, &cwd, &mut facts);
    if let Err(error) = &result
        && matches!(
            error.code.as_str(),
            "service_tier_not_allowed" | "fast_request_forbidden" | "speed_unsupported"
        )
    {
        facts["confirmed"] = json!(false);
        facts["error"] = json!(error.code);
        report(&cwd, &facts);
    }
    result
}

fn run_server(program: &str, request: &LaunchRequest, cwd: &Path, facts: &mut Value) -> Result<()> {
    // Keep the dispatch group. Closing the input also tells app-server to exit
    // if this adapter is terminated before it receives turn/completed.
    let mut child = Command::new(program)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| LaunchError::new("native_launch_failed", e.to_string()))?;
    let mut wire = Wire {
        input: child.stdin.take().unwrap(),
        output: BufReader::new(child.stdout.take().unwrap()),
    };
    let result = wire.turn(request, cwd, facts);
    drop(wire);
    let _ = child.kill();
    child.wait().map_err(|e| protocol(e.to_string()))?;
    result
}

struct Wire<I, O> {
    input: I,
    output: O,
}

impl<I: Write, O: BufRead> Wire<I, O> {
    fn send(&mut self, msg: Value) -> Result<()> {
        writeln!(self.input, "{msg}")
            .and_then(|_| self.input.flush())
            .map_err(|e| protocol(e.to_string()))
    }

    fn next(&mut self) -> Result<Value> {
        let mut line = String::new();
        if self
            .output
            .read_line(&mut line)
            .map_err(|e| protocol(e.to_string()))?
            == 0
        {
            return Err(protocol("Codex 在回合结束前断开了连接"));
        }
        let msg: Value = serde_json::from_str(&line).map_err(|e| protocol(e.to_string()))?;
        if msg.get("method").is_some() && msg.get("id").is_some() {
            return Err(protocol("无人值守启动收到需要交互的请求"));
        }
        Ok(msg)
    }

    fn rpc(&mut self, id: u64, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"id":id,"method":method,"params":params}))?;
        loop {
            let mut msg = self.next()?;
            if msg["id"] == id {
                return response(&mut msg);
            }
        }
    }

    fn turn(&mut self, request: &LaunchRequest, cwd: &Path, facts: &mut Value) -> Result<()> {
        self.rpc(
            1,
            "initialize",
            json!({"clientInfo":{"name":"aigit-agent","version":env!("CARGO_PKG_VERSION")}}),
        )?;
        self.send(json!({"method":"initialized","params":{}}))?;
        let mut thread = json!({"cwd":cwd,"approvalPolicy":"never","sandbox":"danger-full-access"});
        let mut turn = json!({"input":[{"type":"text","text":request.prompt}]});
        if let Some(model) = &request.model {
            thread["model"] = json!(model);
            turn["model"] = json!(model);
        }
        if let Some(effort) = &request.effort {
            thread["config"] = json!({"model_reasoning_effort":effort});
            turn["effort"] = json!(effort);
        }
        if let Some(speed) = request.speed {
            // An omitted tier inherits the original thread's fast setting.
            let tier = match speed {
                Speed::Standard => Value::Null,
                Speed::Fast => json!("fast"),
            };
            thread["serviceTier"] = tier.clone();
            turn["serviceTier"] = tier;
        }
        let method = if let Some(session) = &request.session {
            thread["threadId"] = json!(session);
            thread["excludeTurns"] = json!(true);
            "thread/resume"
        } else {
            "thread/start"
        };
        let opened = self.rpc(2, method, thread)?;
        let session = opened["thread"]["id"]
            .as_str()
            .filter(|s| is_session_uuid(s))
            .ok_or_else(|| protocol("Codex 未返回有效会话号"))?;
        if request.session.as_deref().is_some_and(|s| s != session) {
            return Err(protocol("Codex 返回的会话号与续开请求不符"));
        }
        facts["session"] = json!(session);
        settings(facts, &opened, "reasoningEffort");
        report(cwd, facts);
        if opened["approvalPolicy"] != "never" || opened["sandbox"]["type"] != "dangerFullAccess" {
            return Err(protocol("Codex 未确认无人值守所需的权限"));
        }
        if request.speed.is_some() && facts["speed"] != json!(request.speed) {
            return Err(LaunchError::new(
                "speed_unsupported",
                "Codex 未确认指定的启动速度",
            ));
        }
        turn["threadId"] = json!(session);
        self.send(json!({"id":3,"method":"turn/start","params":turn}))?;
        self.events(cwd, session, facts)
    }

    fn events(&mut self, cwd: &Path, session: &str, facts: &mut Value) -> Result<()> {
        let mut id = None;
        let mut executed = false;
        let mut needs_report = true;
        let mut terminal_error = None;
        loop {
            let mut msg = match self.next() {
                Ok(msg) => msg,
                Err(error) => return Err(terminal_error.unwrap_or(error)),
            };
            if msg["id"] == 3 {
                if let Some(error) = msg.get("error") {
                    return Err(turn_failure(error, facts, executed));
                }
                let result = response(&mut msg)?;
                let turn = &result["turn"];
                let actual = turn["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| protocol("Codex 未返回回合号"))?;
                if id.as_deref().is_some_and(|s| s != actual) {
                    return Err(protocol("Codex 返回的回合号不一致"));
                }
                id = Some(actual.to_owned());
                if turn["status"] == "failed" {
                    return Err(turn_failure(&turn["error"], facts, executed));
                }
                continue;
            }
            let params = &msg["params"];
            if params["threadId"] != session {
                continue;
            }
            let method = msg["method"].as_str().unwrap_or_default();
            if method == "thread/settings/updated" {
                needs_report |= settings(facts, &params["threadSettings"], "effort");
                continue;
            }
            let turn_id = if matches!(method, "turn/started" | "turn/completed") {
                params["turn"]["id"].as_str()
            } else {
                params["turnId"].as_str()
            };
            if method == "turn/started" && id.is_none() {
                id = turn_id.map(str::to_owned);
            }
            if id.is_none() || turn_id != id.as_deref() {
                continue;
            }
            if method == "turn/completed" {
                if params["turn"]["status"] == "completed" {
                    return Ok(());
                }
                let failure = turn_failure(&params["turn"]["error"], facts, executed);
                return Err(if failure.code == "turn_failed" {
                    terminal_error.unwrap_or(failure)
                } else {
                    failure
                });
            }
            let item = &params["item"];
            let evidence = match method {
                "error" if params["willRetry"] == false => {
                    // Let the host finish recording the failed turn before reaping it.
                    terminal_error = Some(turn_failure(&params["error"], facts, executed));
                    false
                }
                "thread/tokenUsage/updated" => params["tokenUsage"]["last"]["totalTokens"]
                    .as_u64()
                    .is_some_and(|tokens| tokens > 0),
                "item/started" | "item/completed" => matches!(
                    item["type"].as_str(),
                    Some(
                        "agentMessage"
                            | "reasoning"
                            | "commandExecution"
                            | "fileChange"
                            | "mcpToolCall"
                    )
                ),
                "model/rerouted" => {
                    if let Some(model) = params["toModel"].as_str() {
                        facts["model"] = json!(model);
                        needs_report = true;
                    }
                    false
                }
                _ => false,
            };
            executed |= evidence;
            if evidence && needs_report {
                facts["confirmed"] = json!(true);
                report(cwd, facts);
                needs_report = false;
            }
            if method == "item/completed"
                && item["type"] == "agentMessage"
                && let Some(text) = item["text"].as_str()
            {
                println!("{text}");
            }
        }
    }
}

fn settings(facts: &mut Value, observed: &Value, effort_key: &str) -> bool {
    let fields = [
        ("model", "model"),
        (effort_key, "effort"),
        ("serviceTier", "speed"),
    ];
    let mut changed = false;
    for (from, to) in fields {
        let Some(value) = observed.get(from) else {
            continue;
        };
        let value = if to == "speed" {
            match value {
                Value::Null => Some("standard"),
                tier if tier == "default" => Some("standard"),
                tier if tier == "fast" || tier == "priority" => Some("fast"),
                _ => None,
            }
        } else {
            value.as_str().filter(|v| !v.is_empty())
        };
        if facts[to].as_str() != value {
            changed = true;
            if let Some(value) = value {
                facts[to] = json!(value);
            } else {
                facts.as_object_mut().unwrap().remove(to);
            }
        }
    }
    changed
}

fn response(msg: &mut Value) -> Result<Value> {
    if let Some(error) = msg.get("error") {
        return Err(failed(error));
    }
    msg.get_mut("result")
        .map(Value::take)
        .ok_or_else(|| protocol("Codex 未返回请求结果"))
}

fn turn_failure(error: &Value, facts: &Value, executed: bool) -> LaunchError {
    // Codex 0.180 may keep only the HTTP status. Scope that signal to a
    // rejected fast request before any evidence of execution.
    let failure = failed(error);
    let info = &error["codexErrorInfo"];
    if failure.code == "turn_failed"
        && facts["speed"] == "fast"
        && !executed
        && [
            "httpConnectionFailed",
            "responseStreamConnectionFailed",
            "responseTooManyFailedAttempts",
        ]
        .iter()
        .any(|kind| info[*kind]["httpStatusCode"] == 403)
    {
        return LaunchError::new(
            "fast_request_forbidden",
            "Codex 快速请求被拒绝（HTTP 403），具体原因未知",
        );
    }
    failure
}

fn failed(error: &Value) -> LaunchError {
    let info = &error["codexErrorInfo"];
    let denied = [info, &error["code"], &error["data"]["code"], &info["code"]]
        .iter()
        .any(|v| {
            matches!(
                v.as_str(),
                Some("service_tier_not_allowed" | "serviceTierNotAllowed")
            )
        });
    if denied || info.get("serviceTierNotAllowed").is_some() {
        return LaunchError::new("service_tier_not_allowed", "Codex 拒绝了快速模式");
    }
    LaunchError::new(
        "turn_failed",
        error["message"].as_str().unwrap_or("Codex 回合未完成"),
    )
}
