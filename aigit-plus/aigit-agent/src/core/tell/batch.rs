//! One directory lock, commit and wake for all accepted requests. Validate
//! commit arguments before acquiring the lock, once per distinct premise.
use super::{
    Place, Request, TELL, apply_item, failure, main_commit, parse_request, state, version_commit,
};
use crate::core::wake;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Deserialize)]
struct Batch {
    protocol: u32,
    items: Vec<Vec<String>>,
}

pub(super) fn read(cwd: &Path) -> Result<Value, Value> {
    let batch: Batch = serde_json::from_reader(std::io::stdin().lock())
        .map_err(|e| failure("usage", format!("无法读入批量提醒 {e}")))?;
    if batch.protocol != 1 {
        return Err(failure("protocol", "批量提醒需要 protocol 1"));
    }
    let requests = batch
        .items
        .iter()
        .map(|args| parse_request(args, true))
        .collect();
    let results: Vec<Value> = apply(cwd, requests)?
        .into_iter()
        .map(|r| r.unwrap_or_else(|e| e))
        .collect();
    Ok(json!({"ok":true, "protocol":1, "results":results}))
}

pub(super) struct Receipt {
    pub answer: Value,
    pub changed: bool,
    pub should_wake: bool,
}

type Commit = (String, String);
struct Verified {
    request: Request,
    version: Option<Commit>,
    main: Option<Commit>,
}

fn verify(place: &Place, requests: Vec<Result<Request, Value>>) -> Vec<Result<Verified, Value>> {
    let mut versions = BTreeMap::new();
    let mut mains = BTreeMap::new();
    requests
        .into_iter()
        .map(|request| {
            let request = request?;
            let version = request
                .parsed
                .version
                .as_ref()
                .map(|v| {
                    versions
                        .entry(v.clone())
                        .or_insert_with(|| version_commit(place, v))
                        .clone()
                })
                .transpose()?;
            let main = request
                .parsed
                .main
                .as_ref()
                .map(|m| {
                    mains
                        .entry(m.clone())
                        .or_insert_with(|| main_commit(place, m))
                        .clone()
                })
                .transpose()?;
            Ok(Verified {
                request,
                version,
                main,
            })
        })
        .collect()
}

pub(super) fn apply(
    cwd: &Path,
    requests: Vec<Result<Request, Value>>,
) -> Result<Vec<Result<Value, Value>>, Value> {
    let Some(place) = Place::locate(cwd) else {
        return Err(failure(
            "not_aigit",
            format!("{} 不是用着 aigit 的仓库里的工作目录", cwd.display()),
        ));
    };
    let verified = verify(&place, requests);
    if verified.iter().all(Result::is_err) {
        return Ok(verified
            .into_iter()
            .filter_map(Result::err)
            .map(Err)
            .collect());
    }
    let root = place.root.to_string_lossy();
    let data = place.data();
    let state_error = |e| failure("state", e);
    let mut locked = state::lock_light(&data, &root).map_err(state_error)?;
    let mut changed = false;
    let mut wake_requested = false;
    let mut follow_up = false;
    let mut results = Vec::with_capacity(verified.len());
    for item in verified {
        let receipt = item.and_then(|item| {
            let args = &item.request.parsed;
            if (args.writers || args.responsible) && !item.request.paths.is_empty() {
                locked.ensure_seen_loaded().map_err(state_error)?;
            }
            apply_item(&mut locked.state, item.request, item.version, item.main)
        });
        results.push(receipt.map(|r| {
            changed |= r.changed;
            wake_requested |= r.should_wake;
            follow_up |= r.answer["waiting"] == true && r.answer["todo"] == true;
            r.answer
        }));
    }
    let should_wake = wake_requested && wake::may_wake(&locked.state);
    if should_wake {
        locked.ensure_seen_loaded().map_err(state_error)?;
    }
    if changed || (locked.state.recovered && results.iter().any(Result::is_ok)) {
        locked.save(true).map_err(state_error)?;
    }
    // Waking is best effort only after the whole accepted set is durable.
    if follow_up && locked.state.session.ended.is_some() {
        let state = locked.state.clone();
        drop(locked);
        if let Err(e) = wake::follow_up(&state) {
            aigit_plugin_kit::warn!("aigit-agent: {e}");
        }
    } else if should_wake {
        match wake::wake(&data, locked) {
            Ok(relocked) => {
                for answer in results.iter_mut().flatten() {
                    if answer["waiting"] == true
                        && let Some(key) = answer["key"].as_str()
                    {
                        answer["waiting"] = json!(
                            relocked
                                .state
                                .note(TELL, key)
                                .is_some_and(|n| !n.finished())
                        );
                    }
                }
            }
            Err(e) => aigit_plugin_kit::warn!("aigit-agent: {e}"),
        }
    }
    Ok(results)
}
