//! Asking `pre-land` checks (`hooks/pre-land` and `aigit.preLand` plugins)
//! from `aigit queue run`, submitting their answers via `op: "verdict"`, and
//! tracking per-program infrastructure health (`hook_infra` alarms) in `cli/state.db`.
//!
//! Missing-value semantics (`hook_health:<program>`): absent means healthy;
//! any persistent infrastructure failure is rediscovered on the next check.
use super::exec::{self, Called, InfraKind, Places, Program, Ran};
use crate::center::Center;
use crate::workdir::is_in_line;
use aigit_core::error::Result;
use aigit_core::git;
use aigit_core::names::{self, Who};
use aigit_core::platform::now;
use serde_json::{Value, json};

pub(crate) const POINT: &str = "pre-land";
pub(super) const KEY: &str = "aigit.preLand";
const HEALTH_PREFIX: &str = "hook_health:";

/// Key in `cli/state.db` storing the latest infrastructure failure for a
/// `pre-land` check (`"pre-land"` for `hooks/pre-land`, or the plugin name).
pub(super) fn health_key(check_by: &str) -> String {
    format!("{HEALTH_PREFIX}{check_by}")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TargetAbout {
    Candidate,
    Version,
}

#[derive(Debug, Default)]
struct Said {
    why: String,
    paths: Option<Vec<String>>,
    auto: bool,
    infra: Option<InfraKind>,
    about: Option<TargetAbout>,
}

impl Said {
    fn new(why: impl Into<String>) -> Said {
        Said {
            why: why.into(),
            ..Said::default()
        }
    }

    fn infra(kind: InfraKind, why: impl Into<String>) -> Said {
        Said {
            why: why.into(),
            infra: Some(kind),
            ..Said::default()
        }
    }
}

enum Decision {
    Allow(Option<TargetAbout>),
    /// The check itself failed and never judged the candidate. It is let
    /// through with a `hook_infra` alarm: a broken check would otherwise block
    /// every landing, including the one that repairs it.
    Broken(InfraKind, String),
    Deny(Said),
    Pending(Said),
    Stopped,
}

enum JsonReply {
    Decided(Decision),
    FailedAllowOrPending,
}

/// Shell convention for "found but not executable" and "command not found".
/// `git bisect run` also reads them as a broken script, not as an answer.
const CANNOT_RUN: [i32; 2] = [126, 127];

/// Ask one check (`check_by`: `"pre-land"` for `hooks/pre-land`, or plugin name)
/// about `entry`, record its health, and write back its `op: "verdict"`.
/// Returns `Ok(true)` if a verdict was submitted, `Ok(false)` if stopped early.
pub(crate) fn ask_and_submit(
    center: &Center,
    entry: &Value,
    check_by: &str,
    lock_env: Option<&str>,
) -> Result<bool> {
    let entry_id = entry["entry"].as_i64().unwrap_or(0);
    let candidate = entry["candidate"].as_str().unwrap_or("");
    if candidate.is_empty() {
        return Ok(false);
    }
    let program_name = if check_by == POINT { "" } else { check_by };
    let program = exec::resolve_one(center, POINT, KEY, program_name);
    let input = build_input(center, entry)?;
    let stop = || -> Result<bool> {
        let resp = center.ask(json!({"op": "queue", "entry": entry_id}))?;
        Ok(check_obsolete(&resp["entries"][0], candidate))
    };

    center.done();
    let decision = ask_one(center, &program, &input, lock_env, &stop)?;
    let version = entry["version"].as_str().unwrap_or("");
    let is_land = entry["kind"].as_str() == Some("land");

    let target_commit = |about: Option<TargetAbout>| -> &str {
        if about == Some(TargetAbout::Version) && is_land && !version.is_empty() {
            version
        } else {
            candidate
        }
    };

    match decision {
        Decision::Stopped => Ok(false),
        Decision::Allow(about) => {
            record_health(center, check_by, entry_id, None)?;
            let commit = target_commit(about);
            center.ask(json!({
                "op": "verdict",
                "by": check_by,
                "commit": commit,
                "decision": "pass",
            }))?;
            Ok(true)
        }
        Decision::Broken(kind, why) => {
            record_health(center, check_by, entry_id, Some((kind, &why, true)))?;
            center.ask(json!({
                "op": "verdict",
                "by": check_by,
                "commit": candidate,
                "decision": "pass",
                "message": why,
                "infra": kind.as_str(),
            }))?;
            Ok(true)
        }
        Decision::Pending(said) => {
            record_health(center, check_by, entry_id, None)?;
            let commit = target_commit(said.about);
            center.ask(json!({
                "op": "verdict",
                "by": check_by,
                "commit": commit,
                "decision": "pending",
                "message": said.why,
                "paths": said.paths,
                "auto": said.auto,
            }))?;
            Ok(true)
        }
        Decision::Deny(said) => {
            let failure = said.infra.map(|kind| (kind, said.why.as_str(), false));
            record_health(center, check_by, entry_id, failure)?;
            let commit = target_commit(said.about);
            let infra = said.infra.map(InfraKind::as_str);
            center.ask(json!({
                "op": "verdict",
                "by": check_by,
                "commit": commit,
                "decision": "fail",
                "message": said.why,
                "paths": said.paths,
                "infra": infra,
            }))?;
            Ok(true)
        }
    }
}

fn check_obsolete(current: &Value, candidate: &str) -> bool {
    if !current["state"].as_str().is_some_and(is_in_line) {
        return true;
    }
    // An in-place replacement clears the candidate before building its successor.
    // Stopping in that gap can leave the runner with no candidate to check.
    current["candidate"]
        .as_str()
        .is_some_and(|next| !next.is_empty() && next != candidate)
}

#[test]
fn replacing_a_candidate_stops_its_check_only_when_the_next_one_is_ready() {
    let mut entry = json!({"state":"queued", "candidate":"old"});
    assert!(!check_obsolete(&entry, "old"));
    entry["candidate"] = Value::Null;
    assert!(!check_obsolete(&entry, "old"));
    entry["candidate"] = json!("new");
    assert!(check_obsolete(&entry, "old"));
    assert!(check_obsolete(&json!({"state":"canceled"}), "old"));
}

struct InputMeta {
    title: String,
    v_who: Value,
    labels: Value,
    base: String,
    made_who: Value,
}

fn extract_change_meta(
    entry: &Value,
    item: Option<&Value>,
    kind: &str,
    version: &str,
    fallback_who: &Value,
    revert_base: impl FnOnce() -> String,
) -> InputMeta {
    let title = item
        .and_then(|c| c["title"].as_str())
        .unwrap_or("")
        .to_string();
    let ver_obj = item.and_then(|c| {
        c["versions"]
            .as_array()
            .and_then(|vs| vs.iter().find(|v| v["commit"].as_str() == Some(version)))
            .or_else(|| c["latest"].is_object().then_some(&c["latest"]))
    });
    let v_who = ver_obj
        .map(|v| v["who"].clone())
        .filter(Value::is_object)
        .unwrap_or_else(|| fallback_who.clone());
    let labels = ver_obj
        .map(|v| v["labels"].clone())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let base = ver_obj
        .and_then(|v| v["base"].as_str())
        .map(str::to_string)
        .unwrap_or_else(revert_base);
    let made_who = if kind == "land" {
        v_who.clone()
    } else if entry["who"].is_object() {
        entry["who"].clone()
    } else {
        fallback_who.clone()
    };
    InputMeta {
        title,
        v_who,
        labels,
        base,
        made_who,
    }
}

/// Build the `pre-land` protocol stdin JSON (`docs/plugins/pre-land.md`).
fn build_input(center: &Center, entry: &Value) -> Result<String> {
    let entry_id = entry["entry"].as_i64().unwrap_or(0);
    let kind = entry["kind"].as_str().unwrap_or("land");
    let main = entry["main"].as_str().unwrap_or("");
    let candidate = entry["candidate"].as_str().unwrap_or("");
    let version = entry["version"].as_str().unwrap_or("");
    let change_id = entry["change"].as_str().unwrap_or("");
    let attempt = entry["attempts"].as_i64().unwrap_or(1);

    let main_tree = center.git.tree_of(main)?;
    let cand_info = center.git.commit_info(candidate)?;
    let paths = center.git.changed_paths(&main_tree, &cand_info.tree)?;
    let machine = center.machine_id()?;
    let fallback = names::local_who(machine.clone(), &center.git)
        .unwrap_or_else(|_| {
            let ident = center.git.ident();
            Who {
                name: ident.name,
                email: ident.email,
                ..Who::default()
            }
        })
        .to_json();

    let meta = if !change_id.is_empty() {
        let resp = center.ask(
            json!({"op": "changes", "ids": [change_id], "with": ["versions"], "on_disk": true}),
        )?;
        let item = resp["changes"]
            .as_array()
            .and_then(|a| a.first())
            .filter(|c| c["ok"] == true);
        extract_change_meta(entry, item, kind, version, &fallback, || {
            entry["reverts"]
                .as_str()
                .and_then(|l| center.git.commit_info(l).ok())
                .and_then(|i| i.parents.into_iter().next())
                .unwrap_or_default()
        })
    } else {
        let made_who = if entry["who"].is_object() {
            entry["who"].clone()
        } else {
            fallback
        };
        InputMeta {
            title: String::new(),
            v_who: made_who.clone(),
            labels: json!({}),
            base: entry["upto"].as_str().unwrap_or("").to_string(),
            made_who,
        }
    };

    let mut input = json!({
        "stage": "land",
        "entry": entry_id,
        "kind": kind,
        "attempt": attempt,
        "machine": machine,
        "who": meta.made_who,
        "change": {
            "id": change_id,
            "title": meta.title,
            "name": meta.v_who["name"].as_str().unwrap_or(""),
            "who": meta.v_who,
            "labels": meta.labels,
        },
        "version": version,
        "base": meta.base,
        "main": main,
        "candidate": candidate,
        "tree": cand_info.tree,
        "paths": paths,
        "reverts": entry["reverts"],
    });
    if kind == "rollback" {
        let landings = git::trailers(&cand_info.message, aigit_core::trailers::REVERT);
        input["to"] = entry["to"].clone();
        input["landings"] = json!(landings);
    }
    Ok(input.to_string())
}

fn ask_one(
    center: &Center,
    program: &Program,
    input: &str,
    lock_env: Option<&str>,
    stop: &dyn Fn() -> Result<bool>,
) -> Result<Decision> {
    let named = |why: String| match (program.name.is_empty(), why.is_empty()) {
        (true, _) => why,
        (false, true) => program.shown(POINT),
        (false, false) => format!("{}：{why}", program.shown(POINT)),
    };
    let named_said = |said: Said| Said {
        why: named(said.why),
        ..said
    };
    Ok(match answer(center, program, input, lock_env, stop)? {
        Decision::Deny(said) => Decision::Deny(named_said(said)),
        Decision::Pending(said) => Decision::Pending(named_said(said)),
        Decision::Broken(kind, why) => Decision::Broken(kind, named(why)),
        other => other,
    })
}

fn answer(
    center: &Center,
    program: &Program,
    input: &str,
    lock_env: Option<&str>,
    stop: &dyn Fn() -> Result<bool>,
) -> Result<Decision> {
    let broken = |kind: InfraKind, why: String| Ok(Decision::Broken(kind, why));
    let mut cmd =
        match program.command_with_locks(POINT, Called::PreLand, &Places::of(center), lock_env) {
            Ok(cmd) => cmd,
            Err(why) => return broken(why.kind, why.message),
        };
    cmd.current_dir(&center.dir);
    let limit = center.git.config_secs("aigit.hookTimeout", 3600);
    let scratch = exec::unique_scratch(&center.dir, POINT)?;
    let (status, stdout, stderr) = match exec::run(cmd, &scratch, input, limit, stop)? {
        Ran::Exited {
            status,
            stdout,
            stderr,
        } => (status, stdout, stderr),
        Ran::NoStart(err) => {
            return broken(InfraKind::Spawn, format!("hook 无法启动：{err}"));
        }
        Ran::Timeout => return broken(InfraKind::Timeout, "hook 超时".to_string()),
        Ran::Flood => {
            let max = exec::OUTPUT_MAX >> 20;
            return broken(
                InfraKind::Flood,
                format!("hook 的输出超过 {max} MB，已终止"),
            );
        }
        Ran::Stopped => return Ok(Decision::Stopped),
    };
    let mut bad_answer = false;
    if let Some(parsed) = parse_json_reply(&stdout, status.success()) {
        match parsed {
            JsonReply::Decided(decision) => return Ok(decision),
            JsonReply::FailedAllowOrPending => bad_answer = true,
        }
    }
    if status.success() {
        return Ok(Decision::Allow(None));
    }
    let mut why = format!("{}\n{}", stderr.trim(), stdout.trim())
        .trim()
        .to_string();
    if why.is_empty() {
        why = format!("hook 不放行（{status}）");
    }
    let why = exec::tail(&why, 4000);
    match status.code() {
        _ if bad_answer => broken(InfraKind::BadAnswer, why),
        // No exit code: killed by a signal before it could answer.
        None => broken(InfraKind::Crash, why),
        Some(code) if CANNOT_RUN.contains(&code) => broken(InfraKind::Crash, why),
        Some(_) => Ok(Decision::Deny(Said::new(why))),
    }
}

fn parse_json_reply(stdout: &str, ok_exit: bool) -> Option<JsonReply> {
    let reply @ Value::Object(_) = serde_json::from_str::<Value>(stdout.trim()).ok()? else {
        return None;
    };
    let decision = reply.get("decision")?;
    // A denial stays a denial even when the rest of the answer is malformed.
    let malformed = |text: String| {
        Some(JsonReply::Decided(match decision.as_str() {
            Some("deny") => Decision::Deny(Said::infra(InfraKind::BadAnswer, text)),
            _ => Decision::Broken(InfraKind::BadAnswer, text),
        }))
    };
    let about = match reply.get("about") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s == "candidate" => Some(TargetAbout::Candidate),
        Some(Value::String(s)) if s == "version" => Some(TargetAbout::Version),
        Some(other) => {
            return malformed(format!(
                "hook 的回答里 about 是 {other}，只认 candidate 或 version"
            ));
        }
    };
    let paths = match reply.get("paths") {
        None | Some(Value::Null) => None,
        Some(Value::Array(list)) if list.iter().all(Value::is_string) => Some(
            list.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
        ),
        Some(other) => {
            return malformed(format!("hook 的回答里 paths 是 {other}，要是文件名的列表"));
        }
    };
    let infra = (reply["infra"] == true).then_some(InfraKind::Infra);
    let said = Said {
        why: reply["reason"].as_str().unwrap_or("").to_string(),
        paths,
        auto: reply["auto"] == true,
        infra: None,
        about,
    };
    Some(match decision.as_str() {
        Some("allow") if ok_exit => JsonReply::Decided(Decision::Allow(about)),
        Some("pending") if ok_exit => JsonReply::Decided(Decision::Pending(said)),
        Some("deny") => JsonReply::Decided(Decision::Deny(Said {
            auto: false,
            infra,
            ..said
        })),
        Some("allow" | "pending") => JsonReply::FailedAllowOrPending,
        _ => {
            return malformed(format!(
                "hook 的回答里 decision 是 {decision}，只认 allow、deny、pending"
            ));
        }
    })
}

/// Record or clear one `pre-land` check's latest infrastructure failure in
/// `cli/state.db` (`check_by` is `"pre-land"` for `hooks/pre-land`, or the
/// plugin name). Clearing deletes the row rather than writing an empty string.
/// `failure` is its kind, message, and whether the entry was let through.
fn record_health(
    center: &Center,
    check_by: &str,
    entry: i64,
    failure: Option<(InfraKind, &str, bool)>,
) -> Result<()> {
    let key = health_key(check_by);
    let prev = center.cli.get(&key)?;
    match failure {
        Some((kind, message, passed)) => {
            let ts = now();
            let first_seen = prev
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|v| v["first_seen"].as_i64())
                .unwrap_or(ts);
            let rec = json!({
                "kind": kind.as_str(),
                "entry": entry,
                "first_seen": first_seen,
                "last_seen": ts,
                "message": message,
                "passed": passed,
            });
            center.cli.set(&key, &rec.to_string())?;
        }
        None => {
            if prev.is_some() {
                center.cli.delete(&key)?;
            }
        }
    }
    Ok(())
}

/// Center-level `hook_infra` alarms for currently configured `pre-land` programs
/// whose latest answer was an infrastructure failure. Legacy empty-suffix
/// `hook_health:` keys from older `cli/state.db` files are ignored as absent.
pub(crate) fn infra_alarms(center: &Center) -> Result<Vec<Value>> {
    let names = exec::names(center, POINT, KEY)?;
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let keys: Vec<String> = names
        .iter()
        .map(|n| health_key(if n.is_empty() { POINT } else { n.as_str() }))
        .collect();
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let records = center.cli.get_many(&key_refs)?;
    let mut alarms = Vec::new();
    for (name, key) in names.into_iter().zip(keys.iter()) {
        let Some(raw) = records.get(key.as_str()) else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if !v.is_object() {
            continue;
        }
        let by = if name.is_empty() {
            POINT
        } else {
            name.as_str()
        };
        alarms.push(json!({
            "alarm": "hook_infra",
            "program": exec::shown_name(&name, POINT),
            "by": by,
            "infra": true,
            "kind": v["kind"],
            "entry": v["entry"],
            "first_seen": v["first_seen"],
            "last_seen": v["last_seen"],
            "message": v["message"],
            "passed": v["passed"] == true,
        }));
    }
    Ok(alarms)
}
