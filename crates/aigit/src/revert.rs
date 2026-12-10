//! `aigit revert`: take a landing back, or put main back to a commit.
//! Sends `op: "enqueue"` (`revert` or `to` with `expect.main`) and waits like `land`.
use crate::center::Center;
use crate::text::{s, short, waiting_text};
use crate::wait::{self, WaitOpts, WaitOutcome};
use crate::workdir::{RUNNER_LOCK, ask, cli_entry, not_landed, rejection};
use aigit_core::error::{Error, Result, err};
use aigit_core::git::MAIN;
use aigit_core::{names, platform, trailers};
use serde_json::{Value, json};
use std::path::Path;

/// What to ask for: `what` is a landing commit or a change; `to` a commit.
pub fn run(
    center: &Center,
    dir: &Path,
    what: Option<&str>,
    to: Option<&str>,
    message: &str,
    wait: bool,
) -> Result<(Value, i32)> {
    if wait {
        platform::check_not_held(&center.lock_path(RUNNER_LOCK))?;
    }
    let git = center.git.at(dir);
    let said = |mut req: Value| {
        if !message.is_empty() {
            req["message"] = json!(message);
        }
        let who = names::local_who(center.machine_id()?, &git)?;
        req["who"] = who.to_json();
        ask(center, req)
    };
    let entry = match (what, to) {
        (None, Some(to)) => {
            let Some(target) = git.rev(to)? else {
                return err("not_found", format!("没有提交 {to}"));
            };
            let cur_main = center.main_info(true)?.main;
            said(json!({"op": "enqueue", "to": target, "expect": {"main": cur_main}}))?
        }
        (Some(what), None) => {
            let rev = git.rev(what)?;
            let landing_change = match rev.as_deref() {
                Some(sha) => git
                    .commit_info(sha)
                    .ok()
                    .and_then(|info| info.trailers(trailers::CHANGE).pop()),
                None => None,
            };
            let mut ids = vec![what.to_string()];
            let lc_idx = match landing_change.as_deref() {
                Some(lc) if lc == what => Some(0),
                Some(lc) => {
                    ids.push(lc.to_string());
                    Some(1)
                }
                None => None,
            };
            let resp = ask(
                center,
                json!({"op": "changes", "ids": ids, "with": ["landings"], "on_disk": true}),
            )?;
            let item_what = &resp["changes"][0];
            let landing = rev.as_deref().and_then(|sha| {
                let idx = lc_idx?;
                let item = &resp["changes"][idx];
                (item["ok"] == true
                    && item["landings"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|l| l["main_commit"].as_str() == Some(sha)))
                .then(|| sha.to_string())
            });
            let change: Result<(String, Option<String>)> = if item_what["ok"] == true {
                let cid = item_what["id"].as_str().unwrap_or_default().to_string();
                let last_commit = item_what["last_landing"]["main_commit"]
                    .as_str()
                    .map(str::to_string);
                Ok((cid, last_commit))
            } else {
                let code = match item_what["error"].as_str() {
                    Some("not_found") => "not_found",
                    Some("invalid") => "invalid",
                    Some("usage") => "usage",
                    _ => "error",
                };
                let msg = item_what["message"].as_str().unwrap_or("没有找到这个改动");
                let mut e = Error::new(code, msg);
                if !item_what["data"].is_null() {
                    e = e.with(item_what["data"].clone());
                }
                Err(e)
            };
            match (landing, change) {
                (Some(l), Ok((c, _))) => {
                    let short_l: String = l.chars().take(8).collect();
                    let text =
                        format!("{what} 既对应落地提交 {short_l}，又对应改动 {c}，请写完整编号");
                    return Err(Error::new("usage", text).with(json!({"landing": l, "change": c})));
                }
                (Some(l), Err(e)) if e.code == "usage" => {
                    let short_l: String = l.chars().take(8).collect();
                    let text =
                        format!("{what} 既对应落地提交 {short_l}，又对应多个改动，请写完整编号");
                    return Err(Error::new("usage", text)
                        .with(json!({"landing": l, "candidates": e.data["candidates"]})));
                }
                (Some(l), Err(_)) => said(json!({"op": "enqueue", "revert": l}))?,
                (None, Ok((_, last_commit))) => {
                    let landing =
                        last_commit.ok_or_else(|| Error::new("not_found", "主干上没有这次落地"))?;
                    said(json!({"op": "enqueue", "revert": landing}))?
                }
                (None, Err(e)) if e.code == "usage" => return Err(e),
                (None, Err(_)) if rev.is_some() => return err("not_found", "主干上没有这次落地"),
                (None, Err(e)) => return Err(e),
            }
        }
        _ => {
            let text = "要说撤回哪一次落地（提交或改动号），或者用 --to <提交> 说主干退回到哪里";
            return err("usage", text);
        }
    };
    let entry = cli_entry(&entry);
    if !wait {
        return Ok((json!({"entry": entry}), 0));
    }
    let entry = if entry["state"].as_str() == Some("queued") {
        let id = entry["entry"].as_i64().unwrap_or(0);
        match wait::entry(center, id, WaitOpts::default())? {
            WaitOutcome::Done(e) | WaitOutcome::TimedOut(e) => e,
        }
    } else {
        entry
    };
    let main = center.git.ref_commit(MAIN)?;
    match s(&entry["state"]) {
        "landed" | "noop" => Ok((json!({"entry": entry, "main": main}), 0)),
        _ => {
            let why = rejection(&entry);
            not_landed(entry, "请求", why)
        }
    }
}

pub fn text(v: &Value) -> String {
    let e = &v["entry"];
    let what = match s(&e["kind"]) {
        "rollback" => format!("把主干退回到 {} 的内容", short(&e["to"])),
        _ => format!("撤回落地 {}", short(&e["reverts"])),
    };
    match s(&e["state"]) {
        "landed" => format!("已{what}，主干现在是 {}。", short(&v["main"])),
        "noop" => "主干里已经没有要退的内容。".to_string(),
        "waiting" => waiting_text(e),
        _ => format!("已排队，第 {} 号：{what}。", e["entry"]),
    }
}
