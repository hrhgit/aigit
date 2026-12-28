//! Review the original compiler failure after the foreground command returns.
//! Releases a failed check scope when every error is confirmed to come from
//! another directory's main failure, without granting active check credit.
use super::decide::{self, Ask};
use super::local;
use crate::contract::Tool;
use crate::core::delivery::note::{CORE, Note, RecipientSpec, recipient_of};
use crate::core::hook::Call;
use crate::core::place::{Place, same_dir};
use crate::core::snapshot::Snapshot;
use crate::core::state::{self, DirState, Locked, ReadResult};
use crate::core::texts;
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::diagnostics::{
    build::system,
    definition,
    review::{Reply, Request},
};
use aigit_plugin_kit::{aigit, fsutil, platform, short_id};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    KeepBlocked,
    ReleaseVerified,
    ReleaseUnverified,
}

fn decide(
    reply: &Reply,
    dir: &Path,
    current_change: Option<&str>,
    origin_change: Option<&str>,
) -> Decision {
    let Some(origin) = reply.origin.as_ref() else {
        return Decision::KeepBlocked;
    };
    if !origin.all_errors {
        return Decision::KeepBlocked;
    }
    let own_change = current_change
        .zip(origin_change)
        .is_some_and(|(cur, orig)| cur == orig);
    let own_dir = origin
        .dir
        .as_deref()
        .is_some_and(|origin_dir| same_dir(Path::new(origin_dir), dir));
    if own_change || own_dir {
        return Decision::KeepBlocked;
    }
    match reply.retry.as_ref() {
        Some(retry) if retry.state == "pass" => Decision::ReleaseVerified,
        Some(_) => Decision::KeepBlocked,
        None => Decision::ReleaseUnverified,
    }
}

fn origin_commit_change(place: &Place, commit: &str) -> Result<Option<String>, String> {
    let msg = place.git(&["log", "-1", "--format=%B", commit])?;
    Ok(aigit_plugin_kit::git::trailers(&msg, "Aigit-Change").pop())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Failure {
    // Older entries have no build context. Their active failure still stands.
    #[serde(default)]
    request: Option<Request>,
    #[serde(default)]
    recipient: String,
    #[serde(default)]
    result: Reply,
}

pub(super) fn configured_definition(root: &Path) -> Option<String> {
    let fields = aigit_plugin_kit::git::config_regexp_in(root, r"^aigit-test\.").ok()?;
    fields
        .iter()
        .any(|(key, value)| {
            (key.ends_with(".cmd") || key.ends_with(".fastcmd")) && !value.trim().is_empty()
        })
        .then(|| aigit_plugin_kit::diagnostics::fingerprint(&fields).ok())
        .flatten()
}

pub(super) fn may_compare(command: &str) -> bool {
    direct_command(command).starts_with("cargo ") && command.contains("--message-format")
        || crate::core::check_cmd::is_local(command)
}

pub(super) fn direct_command(command: &str) -> &str {
    let command = command.trim();
    command
        .strip_prefix("aigit test exec -- ")
        .unwrap_or(command)
}

impl Failure {
    pub(super) fn capture(
        call: &Call,
        tool: &Tool,
        snap: &Snapshot,
        local: Option<&local::Unit>,
        before_definition: String,
    ) -> Option<Self> {
        if call.diagnostics.is_empty()
            || !same_dir(&call.place.cwd, &call.place.root)
            || definition(&call.place.root).ok()? != before_definition
        {
            return None;
        }
        let command = tool.command.as_deref()?;
        let (block, command, build) = if crate::core::check_cmd::is_local(command) {
            let unit = local?;
            let block = format!("block:{}", unit.block);
            (Some(block), unit.cmd.as_str(), unit.system.clone()?)
        } else {
            let command = direct_command(command);
            (None, command, system(&call.place.root, &[], command))
        };
        if !build.is_known() {
            return None;
        }
        Some(Self {
            request: Some(Request {
                version: snap.version.clone()?,
                base: snap.version_base.clone()?,
                definition: before_definition,
                block,
                command_hash: aigit_plugin_kit::hash::sha256_hex(command.as_bytes()),
                system: build,
                diagnostics: call.diagnostics.to_vec(),
            }),
            recipient: recipient_of(call.event).into(),
            result: Reply::default(),
        })
    }

    pub(super) fn same_check(&self, other: &Self) -> bool {
        self.request == other.request
    }
}

pub(in crate::core) fn wake_review(place: &Place, pending: bool) -> Result<(), String> {
    if !pending {
        return Ok(());
    }
    let dir = place.data().join("agent");
    let Some(lock) =
        fsutil::try_lock_exclusive(&dir.join("review.lock")).map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    drop(lock);
    platform::spawn_detached(
        &platform::invoked_exe().map_err(|e| e.to_string())?,
        &["_review-checks"],
        &place.common,
        &dir.join("review.log"),
        &[("AIGIT_EXE", &aigit::exe())],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub(in crate::core) fn review_pending(cwd: &Path) -> Result<(), String> {
    let place = Place::locate_repo(cwd).ok_or("找不到中心")?;
    let data = place.data();
    let Some(_lock) =
        fsutil::try_lock_exclusive(&data.join("agent/review.lock")).map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    for entry in state::scan_all(&data) {
        if let Ok(ReadResult::Ok(observed)) = entry.result
            && observed.landing.has_compiler_review()
            && let Err(e) = review_directory(&data, &observed)
        {
            eprintln!("aigit-agent: {}: {e}", observed.dir);
        }
    }
    Ok(())
}

impl super::state::LandingTrack {
    pub(in crate::core) fn has_compiler_review(&self) -> bool {
        self.review
            .values()
            .any(|f| f.request.is_some() && f.result.retry.is_none())
    }
}

fn current_version(
    place: &Place,
    client: &Client,
    observed: &DirState,
    request: &Request,
) -> Option<Snapshot> {
    let status = client.status().ok()?;
    let snap = Snapshot::from(&status);
    if status["record"]["state"] != "clean" || snap.change != observed.repo.change {
        return None;
    }
    if snap.version.as_deref() == Some(&request.version) {
        return Some(snap);
    }
    // Following main may create a new version without changing the pending
    // edit. Compare the actual version tree to the same three-way merge.
    let base = snap.version_base.as_deref()?;
    if !place.is_ancestor(&request.base, base) {
        return None;
    }
    let tree = place
        .git(&["rev-parse", &format!("{}^{{tree}}", request.version)])
        .ok()?;
    let answer = client
        .request(&json!({"op":"merge", "base":request.base,
        "tree":tree, "theirs":base}))
        .ok()?;
    if !answer["conflicts"].as_array().is_some_and(Vec::is_empty)
        || answer["tree"].as_str() != snap.version_tree.as_deref()
    {
        return None;
    }
    Some(snap)
}

fn review_directory(data: &Path, observed: &DirState) -> Result<(), String> {
    let Some(place) = Place::locate_at(Path::new(&observed.dir)) else {
        return Ok(());
    };
    if !same_dir(&place.data(), data) {
        return Ok(());
    }
    let client = Client::new(&place.root);
    for (scope, failure) in &observed.landing.review {
        let Some(request) = failure
            .request
            .as_ref()
            .filter(|_| failure.result.retry.is_none())
        else {
            continue;
        };
        let Some(before) = current_version(&place, &client, observed, request) else {
            continue;
        };
        let body = serde_json::to_vec(request).map_err(|e| e.to_string())?;
        let mut cmd = aigit::command(&place.root);
        cmd.args(["test", "_review", "--json"]);
        let output = aigit::output_result(&mut cmd, Some(&body)).map_err(|e| e.to_string())?;
        if output.code != 0 {
            return Err(output.stderr);
        }
        let reply: Reply = serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
        if reply == failure.result {
            continue;
        }
        let origin_change = match reply.origin.as_ref() {
            Some(origin) => origin_commit_change(&place, &origin.commit)?,
            None => None,
        };
        let decision = decide(
            &reply,
            &place.root,
            observed.repo.change.as_deref(),
            origin_change.as_deref(),
        );
        if reply.origin.is_none() {
            continue;
        }
        let Some(mut after) = current_version(&place, &client, observed, request) else {
            continue;
        };
        if before.version != after.version
            || definition(&place.root).ok().as_ref() != Some(&request.definition)
            || reply
                .retry
                .as_ref()
                .is_some_and(|r| Some(&r.main) != after.main.as_ref())
        {
            continue;
        }
        let mut locked = state::lock_light(data, &observed.dir)?;
        if locked.state.repo.change != observed.repo.change
            || (locked.state.repo.version != observed.repo.version
                && locked.state.repo.version != after.version)
            || locked.state.landing.review.get(scope) != Some(failure)
            || reply
                .retry
                .as_ref()
                .is_some_and(|r| place.main_fast().as_ref() != Some(&r.main))
        {
            continue;
        }
        apply_review(
            &mut locked,
            &place,
            &client,
            &mut after,
            scope,
            failure,
            request,
            reply,
            decision,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_review(
    locked: &mut Locked,
    place: &Place,
    client: &Client,
    after: &mut Snapshot,
    scope: &str,
    failure: &Failure,
    request: &Request,
    reply: Reply,
    decision: Decision,
) -> Result<(), String> {
    let text = render(scope, request, &reply, decision);
    match decision {
        Decision::KeepBlocked => {
            if let Some(entry) = locked.state.landing.review.get_mut(scope) {
                entry.result = reply;
            }
        }
        Decision::ReleaseVerified => {
            super::state::release_check_scope(&mut locked.state, scope, None);
        }
        Decision::ReleaseUnverified => {
            let commit = reply
                .origin
                .as_ref()
                .expect("origin was checked")
                .commit
                .clone();
            super::state::release_check_scope(&mut locked.state, scope, Some(commit));
        }
    }
    let key = review_key(scope);
    let mut note = Note::new(
        RecipientSpec::ids([&failure.recipient]),
        CORE,
        &key,
        false,
        Vec::new(),
        text,
    );
    note.keep = true;
    note.once = true;
    note.premise_mut().version = after.version.clone();
    locked.state.put(note, false);
    if decision != Decision::KeepBlocked && !locked.state.landing.has_failed_checks() {
        let should_land = after.version.is_some()
            && locked
                .state
                .landing
                .skipped_version
                .as_deref()
                .is_some_and(|skipped| {
                    Some(skipped) == after.version.as_deref() || skipped == request.version
                });
        if should_land {
            if let Some(version) = after.version.clone() {
                let _ = decide::land(locked, place, client, after, &version, None, Ask::Timing);
            }
        } else {
            locked.state.landing.skipped_version = None;
        }
    }
    locked.save(true)
}

pub(super) fn review_key(scope: &str) -> String {
    format!(
        "compiler-review:{}",
        aigit_plugin_kit::hash::sha256_hex(scope.as_bytes())
    )
}

fn render(scope: &str, request: &Request, reply: &Reply, decision: Decision) -> String {
    let origin = reply.origin.as_ref().expect("origin was checked");
    let owner = origin
        .dir
        .as_deref()
        .map(|dir| format!("，负责目录 {dir}"))
        .unwrap_or_default();
    let mut text = format!(
        "版本 {} 的 {scope} 检查发现主干已有相同编译错误，最早确认于 {}{owner}。",
        short_id(&request.version),
        short_id(&origin.commit)
    );
    match decision {
        Decision::ReleaseUnverified => {
            text.push_str(texts::REVIEW_RELEASED_UNVERIFIED);
        }
        Decision::ReleaseVerified => {
            let retry = reply.retry.as_ref().expect("verified release has retry");
            text.push_str(&texts::review_released_verified(short_id(&retry.main)));
        }
        Decision::KeepBlocked => {
            if !origin.all_errors {
                text.push_str("还有错误未能归到这个主干故障，本次失败继续保留。");
            }
            if let Some(result) = &reply.retry {
                let status = match result.state.as_str() {
                    "pass" => "通过",
                    "fail" => "失败",
                    "timeout" => "超时",
                    "conflict" => "合并冲突，未执行",
                    "different_environment" => "环境有变化，无法核实",
                    _ => "中断",
                };
                text.push_str(&format!(
                    "在主干 {} 上隔离补测{status}。",
                    short_id(&result.main)
                ));
                if let Some(code) = result.exit_code {
                    text.push_str(&format!("退出码 {code}。"));
                }
                if let Some(log) = &result.log {
                    text.push_str(&format!("输出见 {}。", log.display()));
                }
                text.push_str("主动检查仍待确认。");
            } else {
                text.push_str("编译提前停止，剩余范围还未验证，等待主干修复后补测。");
            }
        }
    }
    text
}

#[cfg(test)]
#[path = "inherited_tests.rs"]
mod tests;
