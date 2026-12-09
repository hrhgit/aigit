//! Who holds a queue request (`queue_holders`), and asking them before the
//! request is canceled or replaced in place (`docs/plugins/pre-land.md`).
//!
//! One rule: any plugin that answered "pending" with `ask_cancel: true` holds
//! the request until either the request reaches a terminal state (`landed`,
//! `rejected`, `canceled`, `noop`) or that plugin's own later answer releases
//! it (`allow`, `pending` without `ask_cancel`, or `allow` to `stage: "cancel"`).
//! Re-asking (`overdue::reask`, `queue retry`), replacing the version, or
//! `aigit.landHere = false` never wipes a holder out.
use super::health;
use super::pre_land::{self, Decision, Said};
use super::runner::is_land_here_wait;
use super::{KEY, POINT, UNSTARTED, entry_json};
use crate::error::{Error, Result};
use crate::hook;
use crate::store::{Store, column, now, one};
use rusqlite::{Connection, params};
use serde_json::json;

/// Inside a write: note that plugin `by` holds `entry` (keeps its original
/// `since` if it already held it).
pub(crate) fn set_hold(db: &Connection, entry: i64, by: &str) -> Result<()> {
    if by.is_empty() || is_land_here_wait(by) {
        return Ok(());
    }
    db.prepare_cached("INSERT OR IGNORE INTO queue_holders(entry, by, since) VALUES(?1, ?2, ?3)")?
        .execute(params![entry, by, now()])?;
    Ok(())
}

/// Inside a write: plugin `by`'s own later answer no longer holds `entry`.
pub(crate) fn release_hold(db: &Connection, entry: i64, by: &str) -> Result<()> {
    if by.is_empty() {
        return Ok(());
    }
    db.prepare_cached("DELETE FROM queue_holders WHERE entry=?1 AND by=?2")?
        .execute(params![entry, by])?;
    Ok(())
}

/// Inside a write: `entry` reached a terminal state; nobody holds it any more.
pub(crate) fn clear_entry(db: &Connection, entry: i64) -> Result<()> {
    db.prepare_cached("DELETE FROM queue_holders WHERE entry=?1")?
        .execute([entry])?;
    Ok(())
}

/// All plugins currently holding `entry`, oldest hold first.
pub(crate) fn holders_of(db: &Connection, entry: i64) -> Result<Vec<String>> {
    column(
        db,
        "SELECT by FROM queue_holders WHERE entry=?1 ORDER BY since, by",
        [entry],
    )
}

/// First plugin holding `entry`, if any (used inside `commit_enqueue` to catch
/// a concurrent hold taken between `prepare_enqueue` and the write transaction).
pub(crate) fn first_holder(db: &Connection, entry: i64) -> Result<Option<String>> {
    one(
        db,
        "SELECT by FROM queue_holders WHERE entry=?1 ORDER BY since, by LIMIT 1",
        [entry],
    )
}

/// How `by` is shown to a person.
fn shown_by(by: &str) -> String {
    if by.is_empty() {
        "hook".to_string()
    } else if by.starts_with("aigit.") {
        by.to_string()
    } else {
        format!("aigit-{by}")
    }
}

enum AskMode {
    Cancel,
    Replace,
}

/// Ask every plugin holding each of `ids` whether the entry may be canceled
/// (`stage: "cancel"`). Does not require `state == "waiting"`: an entry in the
/// `queued`/`asking` re-ask window still asks its holders.
pub(crate) fn ask_cancel_holders(store: &Store, ids: &[i64]) -> Result<()> {
    ask_cancel_holders_with(store, ids, AskMode::Cancel)
}

/// Ask every plugin holding `id` before replacing its version in place; if any
/// refuses or says pending, refuse with error code `held`.
pub(crate) fn ask_replace_holders(store: &Store, id: i64) -> Result<()> {
    ask_cancel_holders_with(store, &[id], AskMode::Replace)
}

fn ask_cancel_holders_with(store: &Store, ids: &[i64], mode: AskMode) -> Result<()> {
    let mut programs = None;
    let mut machine: Option<String> = None;
    for &id in ids {
        let holders = holders_of(&store.db, id)?;
        if holders.is_empty() {
            continue;
        }
        let Some(entry) = entry_json(&store.db, id)? else {
            continue;
        };
        let state = entry["state"].as_str().unwrap_or("");
        if !UNSTARTED.contains(&state) {
            continue;
        }
        let list = match &programs {
            Some(list) => list,
            None => programs.insert(hook::programs(store, POINT, KEY)?),
        };
        let machine_id = match &machine {
            Some(m) => m.as_str(),
            None => machine.insert(store.machine_id()?).as_str(),
        };
        let mut input = entry.clone();
        input["stage"] = json!("cancel");
        input["machine"] = json!(machine_id);
        let input_text = input.to_string();
        for by in holders {
            let Some(program) = list.iter().find(|p| p.name == by) else {
                // Plugin no longer named at `aigit.preLand`: holds nothing any more.
                store.write(|db| release_hold(db, id, &by))?;
                continue;
            };
            store.git.rest(); // it may ask far away
            let scratch = format!("cancel-{id}");
            let decision = pre_land::ask_one(store, program, &input_text, &scratch, &|| Ok(false))?;
            match decision {
                Decision::Allow => {
                    store.write(|db| {
                        health::record_answer(db, id, &by, None, "")?;
                        release_hold(db, id, &by)
                    })?;
                }
                Decision::Canceled => {}
                Decision::Deny(said) => {
                    store.write(|db| health::record_answer(db, id, &by, said.infra, &said.why))?;
                    return Err(match mode {
                        AskMode::Cancel => refusal(id, "cancel_refused", "取消不了", &said, &by),
                        AskMode::Replace => held_error(id, &said, &by),
                    });
                }
                Decision::Pending(said) => {
                    store.write(|db| health::record_answer(db, id, &by, None, ""))?;
                    return Err(match mode {
                        AskMode::Cancel => refusal(
                            id,
                            "cancel_pending",
                            "取消已经转给插件，还没确认",
                            &said,
                            &by,
                        ),
                        AskMode::Replace => held_error(id, &said, &by),
                    });
                }
            }
        }
    }
    Ok(())
}

fn refusal(id: i64, code: &'static str, head: &str, said: &Said, by: &str) -> Error {
    let text = format!("请求 {id} {head}：{}", said.why);
    let mut data = said.detail(by);
    data["entry"] = json!(id);
    Error::new(code, text).with(data)
}

fn held_error(id: i64, said: &Said, by: &str) -> Error {
    let who = shown_by(by);
    let text = match said.why.is_empty() || said.why == who {
        true => format!("上一版已交给 {who}，等它有结果再落这一版"),
        false => format!("上一版已交给 {who}，等它有结果再落这一版：{}", said.why),
    };
    let mut data = said.detail(by);
    data["entry"] = json!(id);
    data["reason"] = json!(said.why);
    Error::new("held", text).with(data)
}

/// Race fallback inside `commit_enqueue` if a holder appeared after `prepare_enqueue`.
pub(crate) fn held_in_tx(id: i64, by: &str) -> Error {
    let why = "已有插件拿着上一版";
    let text = format!("上一版已交给 {}，等它有结果再落这一版", shown_by(by));
    let data = json!({"entry": id, "by": by, "message": why, "reason": why});
    Error::new("held", text).with(data)
}
