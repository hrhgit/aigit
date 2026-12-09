//! `aigit revert`: take a landing back, or put main back to a commit, for
//! people. Both are the kernel's `revert` request (docs/core/merge.md,
//! "撤回一次落地" and "退回到某个提交"), waited for the way `land` waits.
use crate::text::{s, short, waiting_text};
use crate::wait::{self, WaitOpts, WaitOutcome};
use crate::workdir::{ask, not_landed, rejection};
use aigit_core::Store;
use aigit_core::error::{Result, err};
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
    // Names are read where the command is run: `HEAD~2` there is what one means.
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
            said(json!({"op": "revert", "to": target}))?
        }
        // A landing commit, or else a change (its id or the start of it).
        (Some(what), None) => {
            if let Some(l) = git.rev(what)? {
                match said(json!({"op": "revert", "landing": l})) {
                    Ok(answer) => answer,
                    Err(e) if e.code == "not_found" => {
                        match ask(store, json!({"op": "show", "id": what})) {
                            Ok(shown) => {
                                said(json!({"op": "revert", "change": shown["change"]["id"]}))?
                            }
                            Err(_) => return Err(e),
                        }
                    }
                    Err(e) => return Err(e),
                }
            } else {
                let shown = ask(store, json!({"op": "show", "id": what}))?;
                said(json!({"op": "revert", "change": shown["change"]["id"]}))?
            }
        }
        _ => {
            let text = "要说撤回哪一次落地（提交或改动号），或者用 --to <提交> 说主干退回到哪里";
            return err("usage", text);
        }
    };
    if !wait {
        return Ok((json!({"entry": entry}), 0));
    }
    let id = entry["entry"].as_i64().unwrap_or(0);
    let entry = match wait::entry(
        store,
        id,
        WaitOpts {
            command: "revert",
            ..WaitOpts::default()
        },
    )? {
        WaitOutcome::Done(e) | WaitOutcome::TimedOut(e) => e,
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
    let what = if e["to"].is_string() {
        format!("把主干退回到 {} 的内容", short(&e["to"]))
    } else {
        format!("撤回落地 {}", short(&e["reverts"]))
    };
    match s(&e["state"]) {
        "landed" => format!("已{what}，主干现在是 {}。", short(&v["main"])),
        "noop" => "主干里已经没有要退的内容。".to_string(),
        "waiting" => waiting_text(e),
        _ => format!("已排队，第 {} 号：{what}。", e["entry"]),
    }
}
