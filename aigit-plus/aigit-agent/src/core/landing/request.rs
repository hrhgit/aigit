//! Keep one exact enqueue until the center acknowledges it. A queue number alone
//! is not a receipt: a newer version can take over that number in place.

use super::decide::Landing;
use crate::core::place::{Place, same_dir};
use crate::core::snapshot::{LandingView, LastLanded, QueueEntry, Snapshot};
use crate::core::state::{DirState, Locked};
use aigit_plugin_kit::center::{Client, Refused};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Observed {
    entry: i64,
    version: String,
    state: String,
}

impl From<&QueueEntry> for Observed {
    fn from(e: &QueueEntry) -> Self {
        Self {
            entry: e.entry,
            version: e.version.clone(),
            state: e.state.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Pending {
    pub(super) change: String,
    pub(super) version: String,
    message: String,
    files: Option<i64>,
    /// Signal 4 asks for the previous version, while `latest` is already newer.
    latest: String,
    dir_id: Option<String>,
    previous: Option<Observed>,
    previous_landing: Option<String>,
    pub(super) commit: bool,
    reason: String,
    lookup_error: Option<String>,
    reported: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct RequestError {
    change: String,
    version: String,
    latest: String,
    code: String,
    reason: String,
}

fn same_pending_context(view: &LandingView, change: &str, latest: &str, version: &str) -> bool {
    view.change.as_deref() == Some(change)
        && view.version.as_deref() == Some(latest)
        && view
            .last_landed
            .as_ref()
            .is_none_or(|l| l.version != version)
}

impl RequestError {
    pub(super) fn current(&self, view: &LandingView) -> bool {
        same_pending_context(view, &self.change, &self.latest, &self.version)
            && view
                .last_entry
                .as_ref()
                .is_none_or(|e| e.version != self.version)
    }

    pub(super) fn stops(&self, change: &str, version: &str) -> bool {
        self.change == change
            && self.version == version
            && matches!(
                self.code.as_str(),
                "canceled" | "replaced" | "closed" | "reverted"
            )
    }

    pub(super) fn status(&self) -> Value {
        json!({
            "change": self.change, "version": self.version,
            "code": self.code, "reason": self.reason,
        })
    }
}

impl Pending {
    pub(super) fn current(&self, view: &LandingView) -> bool {
        same_pending_context(view, &self.change, &self.latest, &self.version)
            && view
                .last_entry
                .as_ref()
                .is_none_or(|e| self.previous_entry(e))
    }

    fn previous_entry(&self, entry: &QueueEntry) -> bool {
        self.previous
            .as_ref()
            .is_some_and(|e| e.entry == entry.entry && e.version == entry.version)
    }

    fn diagnostic(&self) -> String {
        match &self.lookup_error {
            Some(error) => format!("{}。核实失败，{error}", self.reason),
            None => self.reason.clone(),
        }
    }

    pub(super) fn status(&self) -> Value {
        json!({
            "change": self.change, "version": self.version, "message": self.message,
            "files": self.files, "reason": self.diagnostic(),
        })
    }

    fn request(&self) -> Value {
        let mut req = json!({
            "op": "enqueue", "change": self.change, "version": self.version,
            "message": self.message, "expect": {"queue": self.previous},
        });
        if let Some(files) = self.files {
            req["files"] = json!(files);
        }
        req
    }
}

/// `status` uses the same predicates without writing the state back.
pub(super) fn reconcile(state: &mut DirState, view: &LandingView) {
    let track = &mut state.landing;
    if track.pending.as_ref().is_some_and(|p| !p.current(view)) {
        track.pending = None;
    }
    if track
        .request_error
        .as_ref()
        .is_some_and(|e| !e.current(view))
    {
        track.request_error = None;
    }
}

pub(in crate::core) fn report_boundary(state: &mut DirState) {
    if let Some(pending) = &mut state.landing.pending
        && !pending.reported
    {
        aigit_plugin_kit::warn!(
            "aigit-agent: 版本 {} 的落地请求未确认，{}",
            pending.version,
            pending.diagnostic()
        );
        pending.reported = true;
    }
}

pub(super) struct Target<'a> {
    pub(super) change: &'a str,
    pub(super) version: &'a str,
    pub(super) commit: bool,
}

/// Persist before the first send. Only a fresh request resolves a new subject.
pub(super) fn submit(
    locked: &mut Locked,
    place: &Place,
    client: &Client,
    snap: &mut Snapshot,
    target: Target<'_>,
    describe: impl FnOnce(&DirState, &Snapshot) -> (String, Option<i64>),
) -> Landing {
    let Target {
        change,
        version,
        commit,
    } = target;
    let mut first_changed = false;
    let mut pending = if let Some(pending) = locked.state.landing.pending.take()
        && pending.change == change
        && pending.version == version
    {
        pending
    } else {
        let (message, files) = describe(&locked.state, snap);
        let track = &mut locked.state.landing;
        let mut pending = Pending {
            change: change.to_owned(),
            version: version.to_owned(),
            message,
            files,
            latest: snap.version.clone().unwrap_or_else(|| version.to_owned()),
            dir_id: snap.dir_id.clone().or_else(|| place.dir_id()),
            previous: snap.last_entry.as_ref().map(Observed::from),
            previous_landing: snap.last_landed.as_ref().map(|l| l.main.clone()),
            commit,
            reason: "已记录请求，尚未收到回执".into(),
            lookup_error: None,
            reported: false,
        };
        track.request_error = None;
        track.clear_batch();
        track.idle_steps = 0;
        track.clear_checked_if(Some(version));
        // Only fall back to an initial `changes` probe when `dir_id` was not
        // available locally; otherwise `expect.queue` on `enqueue` detects any
        // intervening queue change without an extra subprocess spawn.
        if pending.dir_id.is_none()
            && let Ok(Some(landing)) = probe(client, snap, &mut pending, true, false)
        {
            return landing;
        }
        track.pending = Some(pending.clone());
        if let Err(e) = locked.save(false) {
            pending.reason = format!("发送前保存请求失败，{e}");
            locked.state.landing.pending = Some(pending);
            return Landing::Unconfirmed;
        }
        locked.state.landing.pending = None;
        match send(&mut locked.state, client, snap, &mut pending) {
            SendOutcome::Settled(landing) => return landing,
            SendOutcome::Changed => first_changed = true,
            SendOutcome::Uncertain => {}
        }
        pending
    };

    // Every hook gets one retry, and verifies again if that reply is lost too.
    pending.lookup_error = None;
    for (idx, retry) in [true, false].into_iter().enumerate() {
        let before_send = idx == 0 && first_changed;
        match probe(client, snap, &mut pending, before_send, true) {
            Ok(Some(landing)) => return landing,
            Ok(None) if retry => {
                if let SendOutcome::Settled(landing) =
                    send(&mut locked.state, client, snap, &mut pending)
                {
                    return landing;
                }
            }
            Ok(None) => break,
            Err(reason) => {
                pending.lookup_error = Some(reason);
                break;
            }
        }
    }
    locked.state.landing.pending = Some(pending);
    Landing::Unconfirmed
}

/// A transport failure or an error during the post-enqueue pass can arrive
/// *after* the queue write. Semantic refusals are final for this attempt.
fn uncertain(error: &Refused) -> bool {
    matches!(
        error.code.as_str(),
        "" | "changed"
            | "timeout"
            | "timed_out"
            | "disconnected"
            | "io"
            | "db"
            | "git"
            | "reconcile"
    )
}

enum SendOutcome {
    Settled(Landing),
    Changed,
    Uncertain,
}

fn send(
    state: &mut DirState,
    client: &Client,
    snap: &mut Snapshot,
    pending: &mut Pending,
) -> SendOutcome {
    let mut changed = false;
    pending.reason = match client.answer(&pending.request()) {
        Ok(Ok(raw)) => match receipt(snap, pending, &raw) {
            Ok(landing) => return SendOutcome::Settled(landing),
            Err(reason) => reason.into(),
        },
        Ok(Err(error)) if uncertain(&error) => {
            changed = error.code == "changed";
            format!("{} {}", error.code, error.message)
        }
        Ok(Err(error)) => {
            state.landing.request_error = Some(RequestError {
                change: pending.change.clone(),
                version: pending.version.clone(),
                latest: pending.latest.clone(),
                code: error.code,
                reason: error.message,
            });
            return SendOutcome::Settled(Landing::Refused);
        }
        Err(error) => error.to_string(),
    };
    if changed {
        SendOutcome::Changed
    } else {
        SendOutcome::Uncertain
    }
}

/// A receipt must name the exact operation and target, even when the answer is
/// valid JSON. A landing brought in by Git can have no queue row.
fn receipt(snap: &mut Snapshot, pending: &Pending, raw: &Value) -> Result<Landing, &'static str> {
    if raw["kind"] != "land" || raw["change"] != pending.change || raw["version"] != pending.version
    {
        return Err("回执缺少或不匹配请求的改动和版本");
    }
    if raw["state"] == "landed"
        && raw
            .get("entry")
            .is_some_and(|id| id.is_null() || id.is_i64())
    {
        snap.last_landed = Some(LastLanded {
            version: pending.version.clone(),
            main: raw["candidate"].as_str().unwrap_or_default().to_owned(),
            head: raw["head"].as_str().map(str::to_owned),
        });
        snap.has_conflicts = false;
        snap.last_entry = QueueEntry::from_value(raw);
        return Ok(Landing::Done);
    }
    let entry = QueueEntry::from_value(raw).ok_or("回执缺少条目号或状态")?;
    let result = match entry.state.as_str() {
        "queued" | "waiting" => Landing::Asked(entry.entry),
        "noop" => Landing::Done,
        "rejected" if !raw["reason"].is_string() || raw.get("detail").is_none() => {
            return Err("回执缺少拒绝原因或明细");
        }
        "rejected" | "canceled" => Landing::Refused,
        _ => return Err("回执里的条目状态无法识别"),
    };
    snap.has_conflicts = false;
    snap.last_entry = Some(entry);
    Ok(result)
}

/// Only an unchanged, complete view is evidence of non-delivery. A different
/// last row might hide a cancellation or replacement, so never retry through it.
fn probe(
    client: &Client,
    snap: &mut Snapshot,
    pending: &mut Pending,
    before_send: bool,
    check_history: bool,
) -> Result<Option<Landing>, String> {
    let mut fields = vec!["dir", "queue"];
    if check_history {
        fields.push("landings");
    }
    let raw = client
        .request(&json!({
            "op": "changes", "ids": [pending.change], "with": fields, "on_disk": true,
        }))
        .map_err(|e| e.to_string())?;
    let item = &raw["changes"][0];
    if item["ok"] != true || item["id"] != pending.change {
        return Err(item["message"].as_str().unwrap_or("找不到原改动").into());
    }
    if let Some(main) = raw["main"].as_str().filter(|s| !s.is_empty()) {
        snap.main = Some(main.to_owned());
    }
    let dir = &item["dir"];
    if item["state"] == "closed" || dir["attached"] == false || dir["gone"] == true {
        return Ok(Some(Landing::Refused));
    }
    let id = dir["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("缺少目录号")?;
    let path = dir["path"].as_str().ok_or("缺少目录路径")?;
    let latest = item["latest"]["commit"].as_str().ok_or("缺少最新版本")?;
    if item["state"] != "open" || dir["attached"] != true || dir["gone"] != false {
        return Err("无法核实目录归属".into());
    }
    if !same_dir(client.dir(), Path::new(path)) || latest != pending.latest {
        return Ok(Some(Landing::Refused));
    }
    if pending.dir_id.is_none() {
        pending.dir_id = Some(id.to_owned());
    } else if pending.dir_id.as_deref() != Some(id) {
        return Ok(Some(Landing::Refused));
    }
    // A live external landing takes precedence over a stale local denial.
    let last = item.get("last_landing").ok_or("缺少最近落地记录")?;
    if !last.is_null() {
        let landed = LastLanded::from_value(last).ok_or("最近落地记录不完整")?;
        if landed.version == pending.version {
            snap.last_landed = Some(landed);
            return Ok(Some(Landing::Done));
        }
    }
    let main = raw["main"].as_str().ok_or("缺少主干提交")?;
    if let Some(result) = check_queue(item, main, snap, pending, before_send)? {
        return Ok(Some(result));
    }
    if !check_history {
        return Ok(None);
    }
    check_landings(item, pending)
}

fn check_queue(
    item: &Value,
    main: &str,
    snap: &mut Snapshot,
    pending: &mut Pending,
    initial: bool,
) -> Result<Option<Landing>, String> {
    let queue = item.get("queue").ok_or("缺少队列记录")?;
    if !queue.is_null() {
        let entry = QueueEntry::from_value(queue).ok_or("队列记录不完整")?;
        if queue["kind"] != "land"
            || queue["change"] != pending.change
            || entry.version.is_empty()
            || item["last_entry_state"] != entry.state
        {
            return Err("队列记录与原改动不符".into());
        }
        // A row that predates the current intent cannot be a receipt
        // for its re-evaluation. Re-submit idempotently to the center.
        let previous = pending.previous_entry(&entry);
        let recheck = (previous || initial) && entry.needs_recheck(Some(main));
        if entry.version == pending.version && !recheck {
            return receipt(snap, pending, queue)
                .map(Some)
                .map_err(String::from);
        }
        // An older enqueue (or a conflict/noop awaiting rule recheck) made
        // before the first send should not consume the opportunity to submit.
        if previous
            || recheck
            || (initial && entry.version != pending.version && pending.version == pending.latest)
        {
            pending.previous = Some(Observed::from(&entry));
        } else {
            return Ok(Some(Landing::Refused));
        }
    } else if pending.previous.is_some() || item.get("last_entry_state") != Some(&Value::Null) {
        return Err("原有队列记录已不可查".into());
    }
    Ok(None)
}

fn check_landings(item: &Value, pending: &Pending) -> Result<Option<Landing>, String> {
    let landings = item["landings"].as_array().ok_or("缺少落地明细")?;
    let mut reverted = false;
    for row in landings {
        let version = row["version"].as_str().ok_or("落地明细缺少版本")?;
        if version == pending.version {
            if row["live"].as_bool().ok_or("缺少落地生效状态")? {
                return Ok(Some(Landing::Done));
            }
            reverted = true;
        }
    }
    // A new landing may require catch-up or supersede an earlier Signal 4
    // target. A retry must never restore an intervening revert.
    if reverted
        || item["last_landing"]["main_commit"].as_str() != pending.previous_landing.as_deref()
    {
        return Ok(Some(Landing::Refused));
    }
    Ok(None)
}
