//! Before a request is said to be canceled: ask the plugin that holds it.
//!
//! A plugin at `pre-land` that answers "wait" may have taken the request
//! somewhere else (another center that lands it, a person who approves it).
//! Saying "canceled" here while it still lands there would be a lie. A
//! plugin that does so says `ask_cancel: true` with its "wait"; then every
//! way of canceling the request (`queue cancel`, closing its change) asks it
//! first, at the same point, with `stage: "cancel"`
//! (`docs/plugins/pre-land.md`). It answers as before a landing: allow (it
//! is canceled), deny (it cannot be any more, and why), or wait (the cancel
//! is passed on and not confirmed yet; it runs `aigit queue cancel` again
//! once it is). Only the plugin that holds it is asked, so plugins that
//! never hold a request need not know the stage.
use super::pre_land::{self, Decision, Said};
use super::{KEY, POINT, entry_json};
use crate::error::{Error, Result};
use crate::hook;
use crate::store::Store;
use serde_json::json;

/// Ask the plugin that holds each of `ids` (one waiting, whose plugin said
/// `ask_cancel`) whether it may be canceled. Any that may not stops the
/// whole cancel, nothing changed: `cancel_refused` (it said no) or
/// `cancel_pending` (it passed the cancel on and waits for an answer).
/// A plugin no longer named at `pre-land` holds nothing any more.
pub(crate) fn ask_holders(store: &Store, ids: &[i64]) -> Result<()> {
    for &id in ids {
        let Some(entry) = entry_json(&store.db, id)? else {
            continue;
        };
        let detail = &entry["detail"];
        let held = entry["state"] == "waiting" && detail["ask_cancel"] == true;
        let Some(by) = detail["by"].as_str().filter(|by| held && !by.is_empty()) else {
            continue;
        };
        let programs = hook::programs(store, POINT, KEY)?;
        let Some(program) = programs.iter().find(|p| p.name == by) else {
            continue;
        };
        let mut input = entry.clone();
        input["stage"] = json!("cancel");
        store.git.rest(); // it may ask far away
        let scratch = format!("cancel-{id}");
        let decision =
            pre_land::ask_one(store, program, &input.to_string(), &scratch, &|| Ok(false))?;
        let (code, said, head) = match decision {
            Decision::Allow | Decision::Canceled => continue,
            Decision::Deny(said) => ("cancel_refused", said, "取消不了"),
            Decision::Pending(said) => ("cancel_pending", said, "取消已经转给插件，还没确认"),
        };
        return Err(refusal(id, code, head, &said, by));
    }
    Ok(())
}

fn refusal(id: i64, code: &'static str, head: &str, said: &Said, by: &str) -> Error {
    let text = format!("请求 {id} {head}：{}", said.why);
    let mut data = said.detail(by);
    data["entry"] = json!(id);
    Error::new(code, text).with(data)
}
