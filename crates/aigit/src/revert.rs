//! `aigit revert`: take a landing back, or put main back to a commit, for
//! people. Both are the kernel's `revert` request (docs/core/merge.md,
//! "撤回一次落地" and "退回到某个提交"), waited for the way `land` waits.
use crate::text::{s, short};
use crate::workdir::{ask, rejection, spawn_runner, wait_for};
use aigit_core::error::{Error, Result, err};
use aigit_core::{Store, queue};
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
    if wait && std::env::var_os(queue::IN_HOOK).is_some() {
        let text =
            "这条 aigit revert 是从 pre-land hook 里运行的，等不到结果。在 hook 里加 --no-wait";
        return err("nested", text);
    }
    // Names are read where the command is run: `HEAD~2` there is what one means.
    let git = store.git.at(dir);
    let said = |mut req: Value| {
        if !message.is_empty() {
            req["message"] = json!(message);
        }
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
            let landing = git.rev(what)?;
            let tried = landing.map(|l| said(json!({"op": "revert", "landing": l})));
            match tried {
                Some(Err(e)) if e.code == "not_found" => {
                    let shown = ask(store, json!({"op": "show", "id": what}))?;
                    said(json!({"op": "revert", "change": shown["change"]["id"]}))?
                }
                Some(answer) => answer?,
                None => {
                    let shown = ask(store, json!({"op": "show", "id": what}))?;
                    said(json!({"op": "revert", "change": shown["change"]["id"]}))?
                }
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
    spawn_runner(&store.git.common, &store.dir);
    store.git.rest(); // the wait may be long, and asks git nothing
    let entry = wait_for(store, entry["entry"].as_i64().unwrap_or(0))?;
    let main = store.git.ref_commit(aigit_core::store::MAIN)?;
    match s(&entry["state"]) {
        "landed" | "noop" => Ok((json!({"entry": entry, "main": main}), 0)),
        "waiting" => Ok((json!({"entry": entry}), 2)),
        "canceled" => Err(Error::new("canceled", "这次请求被取消了").with(json!({"entry": entry}))),
        _ => {
            let paths = entry["detail"]["paths"].clone();
            let text = match s(&entry["reason"]) {
                "conflict" => {
                    "撤回请求被退回：后来的落地改过同一处，反过来并不上。主干没动".to_string()
                }
                "missing" => "撤回请求被退回：主干上已经没有它说的那个提交了".to_string(),
                _ => rejection(&entry).replacen("落地请求", "撤回请求", 1),
            };
            Err(Error::new("rejected", text).with(json!({"entry": entry, "paths": paths})))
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
        "waiting" => format!(
            "hook 说还要等：{}\n等的事办完后运行 aigit queue retry {}",
            s(&e["detail"]["message"]),
            e["entry"]
        ),
        _ => format!("已排队，第 {} 号：{what}。", e["entry"]),
    }
}
