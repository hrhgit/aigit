use super::place::Place;
use crate::extension;
use aigit_host_kit::launch::{LaunchError, LaunchRequest, Speed};
use aigit_plugin_kit::{aigit, out::line};
use serde_json::json;
use std::path::Path;

pub(super) const USAGE: &str = "用法：aigit agent start <宿主名> [--resume <会话号>] [--model <模型>] [--effort <强度>] [--prompt <首条消息>] [--unattended [--speed standard|fast]] [--dry-run [--json]]";

pub(super) fn command(cwd: &Path, args: &[String], leading_json: bool) -> i32 {
    let mut json_mode = leading_json;
    match start(cwd, args, &mut json_mode) {
        Ok(code) => code,
        Err(error) => {
            if json_mode {
                line(json!({"ok": false, "error": error.code, "message": error.message}));
            } else {
                aigit_plugin_kit::warn!(code = error.code, "aigit-agent：{}", error.message);
            }
            if error.code == "usage" { 2 } else { 1 }
        }
    }
}

fn start(cwd: &Path, args: &[String], json_mode: &mut bool) -> Result<i32, LaunchError> {
    let (id, request, dry_run) = parse(args, json_mode)?;
    if Place::locate_at(cwd).is_none() {
        return Err(LaunchError::new(
            "no_worktree",
            "请在已接入 aigit 中心的工作目录中启动会话",
        ));
    }
    let plan = match extension::launch_plan(cwd, id, request) {
        Ok(plan) => plan,
        Err(error) => {
            if !dry_run && error.code == "speed_unsupported" {
                aigit_host_kit::launch::report(
                    cwd,
                    &json!({
                        "protocol":1,"host":id,"confirmed":false,"error":error.code
                    }),
                );
            }
            return Err(error);
        }
    };
    if dry_run {
        if *json_mode {
            line(json!({"ok": true, "agent": id, "dir": cwd, "plan": plan}));
        } else {
            line(format!("宿主 {id} 将在 {} 启动", cwd.display()));
            line(json!(plan));
        }
        return Ok(0);
    }

    // A newly launched host provides its own tool-call identity.
    let mut native = aigit::command_with(cwd, Some(Path::new(&plan.program).as_os_str()));
    native.args(&plan.args).env_remove("AIGIT_AGENT");
    for (_, reply) in extension::current_sessions(cwd) {
        for name in reply["session_env"].as_array().into_iter().flatten() {
            name.as_str().map(|name| native.env_remove(name));
        }
    }
    let status = native.status().map_err(|error| {
        LaunchError::new("native_launch_failed", format!("无法启动 {id}：{error}"))
    })?;
    Ok(status.code().unwrap_or(1))
}

fn parse<'a>(
    args: &'a [String],
    json_mode: &mut bool,
) -> Result<(&'a str, LaunchRequest, bool), LaunchError> {
    let mut id = None;
    let mut request = LaunchRequest::default();
    let mut dry_run = false;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let slot = match arg {
            "--json" => {
                *json_mode = true;
                continue;
            }
            "--dry-run" => {
                dry_run = true;
                continue;
            }
            "--unattended" => {
                request.unattended = true;
                continue;
            }
            "--speed" => {
                if request.speed.is_some() {
                    return Err(usage("--speed 只接受一次"));
                }
                request.speed = Some(match args.next() {
                    Some("standard") => Speed::Standard,
                    Some("fast") => Speed::Fast,
                    _ => return Err(usage("--speed 需要 standard 或 fast")),
                });
                continue;
            }
            "--resume" => &mut request.session,
            "--model" => &mut request.model,
            "--effort" => &mut request.effort,
            "--prompt" => &mut request.prompt,
            _ if !arg.starts_with('-') && id.is_none() => {
                id = Some(arg);
                continue;
            }
            _ => return Err(usage(format!("不接受参数 {arg:?}"))),
        };
        let value = args.next().ok_or_else(|| usage(format!("{arg} 需要值")))?;
        if slot.is_some()
            || value.trim().is_empty()
            || (arg != "--prompt" && value.starts_with('-'))
        {
            return Err(usage(format!("{arg} 需要提供一个非空值，且只接受一次")));
        }
        *slot = Some(value.to_owned());
    }
    if *json_mode && !dry_run {
        return Err(usage("--json 适用于 --dry-run，实际会话使用终端输入和输出"));
    }
    if request.speed.is_some() && !request.unattended {
        return Err(usage("--speed 需要 --unattended"));
    }
    if request.unattended && request.prompt.is_none() {
        return Err(usage("--unattended 需要 --prompt"));
    }
    let id = id.ok_or_else(|| usage("请指定宿主名"))?;
    Ok((id, request, dry_run))
}

fn usage(message: impl std::fmt::Display) -> LaunchError {
    LaunchError::new("usage", format!("{message}\n{USAGE}"))
}
