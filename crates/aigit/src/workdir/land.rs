//! Work-directory `aigit land`, plus shared formatting of rejected/unlanded
//! queue entries (`not_landed`, `rejection`).
use super::sync::sync;
use super::{Describe, WorkDir, ask, strings, text};
use crate::wait::{self, WaitOpts, WaitOutcome};
use aigit_core::error::{Error, Result, err};
use aigit_core::store::{Store, test_pause};
use serde_json::{Value, json};

/// Turn a rejected queue entry or `rejected` event `data` into one human-
/// readable sentence, using the structured `kind`, `reason`, and `detail.message`.
pub fn rejection(entry: &Value) -> String {
    let what = match entry["kind"].as_str() {
        Some("revert" | "rollback") => "撤回请求",
        _ => "落地请求",
    };
    let msg = text(&entry["detail"]["message"]);
    match entry["reason"].as_str().unwrap_or("") {
        "hook" => format!("{what}被退回：hook 不放行。{msg}"),
        "error" => format!("{what}被退回：处理时出错（{msg}）。可以再试一次"),
        _ if !msg.is_empty() => format!("{what}被退回：{msg}"),
        other => format!("{what}被退回：{other}"),
    }
}

/// `aigit land`: sync, then ask for the current version to be landed.
/// Returns the report and the exit code (0: landed/queued/auto-waiting;
/// 2: manual waiting or `held` by a plugin).
pub fn land(
    store: &Store,
    wd: &mut WorkDir,
    message: &str,
    wait_done: bool,
    describe: &Describe,
) -> Result<(Value, i32)> {
    if wait_done {
        aigit_core::locks::check_not_held(&store.dir.join("queue.lock"))?;
    }
    let before = sync(store, wd, false, describe)?;
    let pending = strings(&before["pending"]);
    if !pending.is_empty() {
        let e = Error::new(
            "conflict",
            "和主干有冲突，没法落地。运行 aigit merge 把冲突写进文件，解完再落地",
        );
        return Err(e.with(json!({"paths": pending})));
    }
    let (Some(change), Some(version)) = (wd.state.change.clone(), wd.state.last_version.clone())
    else {
        return err("nothing", "没有要落地的内容：这个目录和主干一样");
    };
    // Release `aigit-work.lock` before `enqueue` too so an in-place replacement's
    // `stage: "cancel"` ask cannot self-deadlock on this workdir.
    wd.pause("land")?;
    let entry = match ask(
        store,
        json!({"op": "enqueue", "change": change, "version": version, "message": message}),
    ) {
        Ok(entry) => entry,
        Err(e) if e.code == "held" => {
            wd.clear_pause();
            return Ok((e.to_json(), 2));
        }
        Err(e) => {
            wd.clear_pause();
            return Err(e);
        }
    };
    if !wait_done {
        wd.clear_pause();
        return Ok((json!({"entry": entry}), 0));
    }
    let id = entry["entry"].as_i64().unwrap_or(0);
    let waited = wait::entry(store, id, WaitOpts::default());
    test_pause("work_landed");
    wd.resume(store)?;
    let entry = match waited? {
        WaitOutcome::Done(e) | WaitOutcome::TimedOut(e) => e,
    };
    match entry["state"].as_str().unwrap_or("") {
        "landed" | "noop" => match sync(store, wd, false, &Describe::default()) {
            Ok(work) => Ok((json!({"entry": entry, "work": work}), 0)),
            // It did land. Only this directory could not catch up: say both.
            Err(e) => {
                let report =
                    json!({"entry": entry, "work": Value::Null, "work_error": e.to_json()});
                Ok((report, 0))
            }
        },
        _ => {
            let why = rejection(&entry);
            not_landed(entry, "落地请求", why)
        }
    }
}

/// A request waited for that has not landed (`what` it was): the hook said
/// to wait (exit code 0 when `detail.auto` is true, 2 when manual action is
/// needed), it was canceled, or it was turned down (`why`).
pub fn not_landed(entry: Value, what: &str, why: String) -> Result<(Value, i32)> {
    match entry["state"].as_str().unwrap_or("") {
        "waiting" if entry["detail"]["auto"] == true => Ok((json!({"entry": entry}), 0)),
        "waiting" => Ok((json!({"entry": entry}), 2)),
        "canceled" => {
            let text = match entry["reason"] == "replaced" {
                true => format!("这次{what}被同一个改动更新的一版顶替了，落的是新的那一版"),
                false => format!("这次{what}被取消了"),
            };
            let e = Error::new("canceled", text);
            Err(e.with(json!({"entry": entry})))
        }
        _ => {
            let paths = entry["detail"]["paths"].clone();
            Err(Error::new("rejected", why).with(json!({"entry": entry, "paths": paths})))
        }
    }
}
