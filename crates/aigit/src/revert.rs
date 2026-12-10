//! `aigit revert`: take a landing back, or put main back to a commit.
//! Sends `op: "enqueue"` (`revert` or `to` with `expect.main`) and waits like `land`.
use crate::text::{s, short, waiting_text};
use crate::wait::{self, WaitOpts, WaitOutcome};
use crate::workdir::{RUNNER_LOCK, ask, cli_entry, not_landed, rejection};
use aigit_core::Store;
use aigit_core::error::{Error, Result, err};
use serde_json::{Value, json};
use std::path::Path;

/// What to ask for: `what` is a landing commit or a change; `to` a commit.
pub fn run(
    store: &Store,
    dir: &Path,
    what: Option<&str>,
    to: Option<&str>,
    message: &str,
    wait: bool,
) -> Result<(Value, i32)> {
    if wait {
        aigit_core::locks::check_not_held(&store.dir.join(RUNNER_LOCK))?;
    }
    let git = store.git.at(dir);
    let said = |mut req: Value| {
        if !message.is_empty() {
            req["message"] = json!(message);
        }
        let who = aigit_core::names::local_who(store, &git)?;
        req["who"] = who.to_json();
        ask(store, req)
    };
    let entry = match (what, to) {
        (None, Some(to)) => {
            let Some(target) = git.rev(to)? else {
                return err("not_found", format!("没有提交 {to}"));
            };
            let meta = ask(store, json!({"op": "main", "on_disk": true}))?;
            let cur_main = meta["main"].as_str().unwrap_or_default().to_string();
            said(json!({"op": "enqueue", "to": target, "expect": {"main": cur_main}}))?
        }
        (Some(what), None) => {
            store.reconcile_for_write()?;
            let rev = git.rev(what)?;
            let landing = match rev.as_deref() {
                Some(sha) if store.has_landing(sha)? => Some(sha.to_string()),
                _ => None,
            };
            let change = store.resolve_change(what);
            match (landing, change) {
                (Some(l), Ok(c)) => {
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
                (None, Ok(c)) => {
                    let resp = ask(store, json!({"op": "changes", "ids": [c]}))?;
                    let landing = resp["changes"][0]["last_landing"]["main_commit"]
                        .as_str()
                        .ok_or_else(|| Error::new("not_found", "主干上没有这次落地"))?
                        .to_string();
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
        match wait::entry(store, id, WaitOpts::default())? {
            WaitOutcome::Done(e) | WaitOutcome::TimedOut(e) => e,
        }
    } else {
        entry
    };
    let main = store.git.ref_commit(aigit_core::store::MAIN)?;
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
