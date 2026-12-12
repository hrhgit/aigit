//! `aigit revert`: take a landing back, or put main back to a commit.
//! Sends `op: "enqueue"` (`revert` or `to` with `expect.main`) and waits like `land`.
use crate::center::Center;
use crate::text::{s, short, waiting_text};
use crate::wait::{self, WaitOpts, WaitOutcome};
use crate::workdir::{RUNNER_LOCK, ask, cli_entry, item_err, not_landed, rejection, strings};
use aigit_core::error::{Error, Result, err};
use aigit_core::git::{self, Git, MAIN};
use aigit_core::{names, platform, trailers};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

/// Maximum first-parent trunk steps walked when falling back to git history for
/// an unknown change ID (landed on another machine whose version never reached
/// this center). Covers all side branches merged within this window while
/// bounding worst-case miss latency on large legacy repositories.
const TRUNK_CHANGE_SEARCH_LIMIT: usize = 10_000;

/// Extract `Aigit-Change` from a valid landing commit's trailing trailer block,
/// matching the kernel's `CommitTrailers::into_kind` (`Landing`) rules.
fn landing_change_id(body: &str) -> Option<String> {
    if !git::trailers(body, trailers::REVERT).is_empty()
        || !git::trailers(body, trailers::ROLLBACK).is_empty()
        || !git::trailers(body, trailers::ROLLBACK_UPTO).is_empty()
    {
        return None;
    }
    let mut changes = git::trailers(body, trailers::CHANGE);
    let versions = git::trailers(body, trailers::VERSION);
    if changes.is_empty()
        || versions.is_empty()
        || changes.iter().any(String::is_empty)
        || versions.iter().any(String::is_empty)
    {
        return None;
    }
    changes.pop()
}

/// Whether `body` is a valid revert/rollback commit whose trailers revert `landing`.
fn is_revert_of(body: &str, landing: &str) -> bool {
    if !git::trailers(body, trailers::CHANGE).is_empty()
        || !git::trailers(body, trailers::VERSION).is_empty()
    {
        return false;
    }
    let rollbacks = git::trailers(body, trailers::ROLLBACK);
    let rollback_uptos = git::trailers(body, trailers::ROLLBACK_UPTO);
    if (!rollback_uptos.is_empty() && rollbacks.is_empty())
        || rollbacks.iter().any(String::is_empty)
        || rollback_uptos.iter().any(String::is_empty)
    {
        return false;
    }
    let reverts = git::trailers(body, trailers::REVERT);
    !reverts.iter().any(String::is_empty) && reverts.iter().any(|r| r == landing)
}

fn not_found_change_err(what: &str, bounded: bool) -> Error {
    let text = if bounded {
        format!(
            "没有改动 {what}（已在本机中心和主干最近 {TRUNK_CHANGE_SEARCH_LIMIT} 个提交里查找）。如果是更早或别的机器的落地，请用 git log 查看主干上的落地提交号，改传落地提交号运行 aigit revert <落地提交号>"
        )
    } else {
        format!(
            "没有改动 {what}（本机中心和主干历史里都没有这个改动）。如果是撤回别的机器的落地，请用 git log 查看主干上的落地提交号，改传落地提交号运行 aigit revert <落地提交号>"
        )
    };
    Error::new("not_found", text)
}

fn is_landing_reverted_on_trunk(center: &Center, landing: &str, main: &str) -> Result<bool> {
    if landing == main {
        return Ok(false);
    }
    let range = format!("{landing}..{main}");
    let grep = format!("--grep=^Aigit-Revert: {landing}");
    let out = center
        .git
        .run(&["log", "-z", &grep, "--format=%B", &range])?;
    Ok(out.split('\0').any(|msg| is_revert_of(msg, landing)))
}

/// Fallback for `aigit revert <change-id>` when the local center has never seen
/// the change (e.g. landed directly on another machine): search reachable trunk
/// history (`refs/aigit/main`, bounded by `TRUNK_CHANGE_SEARCH_LIMIT` first-parent
/// steps) for landing commits carrying `Aigit-Change: <prefix>`, and return the
/// newest landing that has not been reverted on trunk.
fn find_remote_landing_on_trunk(center: &Center, what: &str) -> Result<String> {
    let prefix = what.to_ascii_lowercase();
    if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(not_found_change_err(what, false));
    }
    let Some(main) = center.git.ref_commit(MAIN)? else {
        return Err(not_found_change_err(what, false));
    };
    let bounded_stop = center
        .git
        .rev(&format!("{main}~{TRUNK_CHANGE_SEARCH_LIMIT}"))?;
    let range = match &bounded_stop {
        Some(stop) => format!("{stop}..{main}"),
        None => main.clone(),
    };
    let grep = format!("--grep=^Aigit-Change: {prefix}");
    let out = center.git.run(&[
        "log",
        "-z",
        "--topo-order",
        &grep,
        "--format=%H%n%B",
        &range,
    ])?;
    let mut distinct = BTreeSet::new();
    let mut landings = Vec::new();
    for rec in out.split('\0') {
        let rec = rec.trim_start_matches(['\n', '\r']);
        let Some((sha, body)) = rec.split_once('\n') else {
            continue;
        };
        let Some(cid) = landing_change_id(body) else {
            continue;
        };
        if cid.starts_with(&prefix) {
            distinct.insert(cid);
            landings.push(sha.to_string());
        }
    }
    match distinct.len() {
        0 => Err(not_found_change_err(what, bounded_stop.is_some())),
        1 => {
            for sha in landings {
                if !is_landing_reverted_on_trunk(center, &sha, &main)? {
                    return Ok(sha);
                }
            }
            Err(Error::new("not_found", "主干上没有这次落地"))
        }
        _ => {
            let mut ids: Vec<String> = distinct.into_iter().collect();
            let more = ids.len() > 10;
            ids.truncate(10);
            let shown = ids.join("、");
            let suffix = if more { " 等" } else { "" };
            let msg = format!("{what} 对应不止一个改动（{shown}{suffix}），请多写几位");
            Err(Error::new("usage", msg).with(json!({"candidates": ids})))
        }
    }
}

/// Resolve a `what` argument (either a landing commit SHA or a change ID/prefix)
/// to the landing commit SHA to revert.
fn resolve_revert_landing(center: &Center, git: &Git, what: &str) -> Result<String> {
    let rev = git.rev(what)?;
    let landing_change = match rev.as_deref() {
        Some(sha) => git
            .commit_info(sha)
            .ok()
            .and_then(|info| info.trailers(trailers::CHANGE).pop()),
        None => None,
    };
    let mut ids = vec![what.to_string()];
    let lc_idx = match landing_change.as_deref() {
        Some(lc) if lc == what => Some(0),
        Some(lc) => {
            ids.push(lc.to_string());
            Some(1)
        }
        None => None,
    };
    let resp = ask(
        center,
        json!({"op": "changes", "ids": ids, "with": ["landings"], "on_disk": true}),
    )?;
    let item_what = &resp["changes"][0];
    let landing = rev.as_deref().and_then(|sha| {
        let idx = lc_idx?;
        let item = &resp["changes"][idx];
        (item["ok"] == true
            && item["landings"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|l| l["main_commit"].as_str() == Some(sha)))
        .then(|| sha.to_string())
    });
    let change: Result<(String, Option<String>)> = if item_what["ok"] == true {
        let cid = item_what["id"].as_str().unwrap_or_default().to_string();
        let last_commit = item_what["last_landing"]["main_commit"]
            .as_str()
            .map(str::to_string);
        Ok((cid, last_commit))
    } else {
        Err(item_err(item_what))
    };
    match (landing, change) {
        (Some(l), Ok((c, _))) => {
            let short_l: String = l.chars().take(8).collect();
            let text = format!("{what} 既对应落地提交 {short_l}，又对应改动 {c}，请写完整编号");
            Err(Error::new("usage", text).with(json!({"landing": l, "change": c})))
        }
        (Some(l), Err(e)) if e.code == "usage" => {
            let short_l: String = l.chars().take(8).collect();
            let text = format!("{what} 既对应落地提交 {short_l}，又对应多个改动，请写完整编号");
            Err(Error::new("usage", text)
                .with(json!({"landing": l, "candidates": e.data["candidates"]})))
        }
        (Some(l), Err(_)) => Ok(l),
        (None, Ok((_, last_commit))) => {
            last_commit.ok_or_else(|| Error::new("not_found", "主干上没有这次落地"))
        }
        (None, Err(e)) if e.code == "usage" => Err(e),
        // A commit that is no landing listed here may still be one whose version has
        // not reached this center (landed on another machine): the kernel decides.
        (None, Err(_)) if let Some(sha) = rev => Ok(sha),
        // Not a known local change and not a commit SHA: search reachable trunk
        // history for a remote landing carrying `Aigit-Change: <what>`.
        (None, Err(e)) if e.code == "not_found" => find_remote_landing_on_trunk(center, what),
        (None, Err(e)) => Err(e),
    }
}

/// What to ask for: `what` is a landing commit or a change; `to` a commit.
pub fn run(
    center: &Center,
    dir: &Path,
    what: Option<&str>,
    to: Option<&str>,
    message: &str,
    wait: bool,
) -> Result<(Value, i32)> {
    if wait {
        platform::check_not_held(&center.lock_path(RUNNER_LOCK))?;
    }
    let git = center.git.at(dir);
    let said = |mut req: Value| {
        if !message.is_empty() {
            req["message"] = json!(message);
        }
        let who = names::local_who(center.machine_id()?, &git)?;
        req["who"] = who.to_json();
        ask(center, req)
    };
    let entry = match (what, to) {
        (None, Some(to)) => {
            let Some(target) = git.rev(to)? else {
                return err("not_found", format!("没有提交 {to}"));
            };
            let cur_main = center.main_info(true)?.main;
            said(json!({"op": "enqueue", "to": target, "expect": {"main": cur_main}}))?
        }
        (Some(what), None) => {
            let landing = resolve_revert_landing(center, &git, what)?;
            said(json!({"op": "enqueue", "revert": landing}))?
        }
        _ => {
            let text = "要说撤回哪一次落地（提交或改动号），或者用 --to <提交> 说主干退回到哪里";
            return err("usage", text);
        }
    };
    let entry = cli_entry(&entry);
    let entry = if wait && entry["state"].as_str() == Some("queued") {
        let id = entry["entry"].as_i64().unwrap_or(0);
        match wait::entry(center, id, WaitOpts::default())? {
            WaitOutcome::Done(e) | WaitOutcome::TimedOut(e) => e,
        }
    } else {
        entry
    };
    if !wait {
        return Ok((json!({"entry": entry}), 0));
    }
    let main = center.git.ref_commit(MAIN)?;
    match s(&entry["state"]) {
        "landed" | "noop" => {
            if s(&entry["state"]) == "landed"
                && let Some(target) = main.as_deref()
            {
                crate::mirror::wait_aligned(center, target);
            }
            let mirror = crate::mirror::state_at(center, main.as_deref())?;
            Ok((json!({"entry": entry, "main": main, "mirror": mirror}), 0))
        }
        _ => {
            let why = rejection(&entry);
            let res = not_landed(entry.clone(), "请求", why);
            enrich_revert_conflict(center, &entry, main.as_deref(), res)
        }
    }
}

/// When a revert/rollback is rejected due to a conflict with later commits,
/// list still-active landings in `data.blocking` and plain non-landing commits
/// in `data.blocking_commits`, plus an honest hint in `data.detail` (Req 8).
pub(crate) fn enrich_revert_conflict(
    center: &Center,
    entry: &Value,
    cur_main: Option<&str>,
    res: Result<(Value, i32)>,
) -> Result<(Value, i32)> {
    let Err(mut err) = res else {
        return res;
    };
    if !matches!(entry["kind"].as_str(), Some("revert" | "rollback"))
        || entry["state"].as_str() != Some("rejected")
        || entry["reason"].as_str() != Some("conflict")
    {
        return Err(err);
    }
    let paths = strings(&entry["detail"]["paths"]);
    if paths.is_empty() {
        return Err(err);
    }
    let after = match entry["kind"].as_str() {
        Some("rollback") => entry["upto"].as_str(),
        _ => entry["reverts"].as_str(),
    };
    let at_main = entry["detail"]["main"]
        .as_str()
        .or_else(|| entry["main"].as_str())
        .or(cur_main);
    let (Some(after), Some(at_main)) = (after, at_main) else {
        return Err(err);
    };
    let (blocking, plain_commits) = find_blocking_commits(center, after, at_main, &paths)?;
    err.message = "撤回请求被拒：这些文件和当前主干冲突。主干没动".to_string();
    let mut sections = Vec::new();
    if !blocking.is_empty() {
        let mut sec = String::from("后来改过同一个文件的落地：");
        for item in &blocking {
            let sha: String = s(&item["commit"]).chars().take(8).collect();
            sec.push_str(&format!("\n  {sha} {}", s(&item["title"])));
        }
        sections.push(sec);
    }
    if !plain_commits.is_empty() {
        let mut sec = String::from("后来改过同一个文件的普通提交（不是落地）：");
        for item in &plain_commits {
            let sha: String = s(&item["commit"]).chars().take(8).collect();
            sec.push_str(&format!("\n  {sha} {}", s(&item["title"])));
        }
        sections.push(sec);
    }
    if !sections.is_empty() {
        let again = if entry["kind"] == "rollback" {
            "退回"
        } else {
            "撤回这次落地"
        };
        if !blocking.is_empty() {
            sections.push(format!(
                "可以用 aigit revert <落地提交> 逐一撤回列出的落地，再{again}。"
            ));
        } else {
            sections.push(format!("处理这些文件的冲突后再{again}。"));
        }
        err.data["detail"] = json!(sections.join("\n"));
    }
    err.data["blocking"] = json!(blocking);
    if !plain_commits.is_empty() {
        err.data["blocking_commits"] = json!(plain_commits);
    }
    Err(err)
}

/// Find still-active landings and plain non-landing commits reachable in
/// `after..at_main` (full DAG, not just `--first-parent`, F14) that touched
/// `paths`, asking the kernel which landings are still live (F34) and using
/// kernel change titles (F45).
fn find_blocking_commits(
    center: &Center,
    after: &str,
    at_main: &str,
    paths: &[String],
) -> Result<(Vec<Value>, Vec<Value>)> {
    if after.is_empty() || at_main.is_empty() || after == at_main || paths.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let range = format!("{after}..{at_main}");
    let mut args = vec![
        "rev-list",
        "--topo-order",
        "--full-history",
        "--simplify-merges",
        &range,
        "--",
    ];
    for p in paths {
        args.push(p.as_str());
    }
    let out = center
        .git
        .run_env(&args, &[("GIT_LITERAL_PATHSPECS", "1")], None)?;
    let mut candidates: Vec<(String, String, String)> = Vec::new();
    let mut plain: Vec<Value> = Vec::new();
    for sha in out.lines() {
        let info = center.git.commit_info(sha)?;
        let body = &info.message;
        let subject = info.subject();
        if !git::trailers(body, trailers::REVERT).is_empty() {
            continue;
        }
        if let Some(change) = git::trailers(body, trailers::CHANGE).pop() {
            candidates.push((sha.to_string(), change, subject.trim().to_string()));
        } else {
            plain.push(json!({
                "commit": sha,
                "title": subject.trim(),
            }));
        }
    }
    Ok((blocking_landings(center, &range, candidates)?, plain))
}

/// Filter candidate landings by their current status and resolve their titles.
fn blocking_landings(
    center: &Center,
    range: &str,
    candidates: Vec<(String, String, String)>,
) -> Result<Vec<Value>> {
    let distinct: HashSet<_> = candidates.iter().map(|(_, change, _)| change).collect();
    let change_ids: Vec<_> = distinct.into_iter().collect();
    let mut undone = HashSet::new();
    let mut found_in_center = HashSet::new();
    let mut titles = HashMap::new();
    for ids in change_ids.chunks(1000) {
        let resp = ask(
            center,
            json!({"op":"changes", "ids":ids,"with":["landings"],"on_disk":true}),
        )?;
        for item in crate::workdir::items(&resp["changes"]) {
            if item["ok"] != true {
                if item["error"] == "not_found" {
                    continue;
                }
                return Err(item_err(item));
            }
            if let Some(cid) = item["id"].as_str() {
                found_in_center.insert(cid.to_owned());
                if let Some(title) = item["title"].as_str().filter(|t| !t.is_empty()) {
                    titles.insert(cid.to_owned(), title.to_owned());
                }
            }
            for l in crate::workdir::items(&item["landings"]) {
                if l["reverted"].is_string()
                    && let Some(commit) = l["main_commit"].as_str()
                {
                    undone.insert(commit.to_owned());
                }
            }
        }
    }
    // A remote version may not have reached this center yet. Its landing and
    // any later revert still have trailers in the reachable git history.
    if candidates
        .iter()
        .any(|(_, id, _)| !found_in_center.contains(id))
    {
        let messages =
            center
                .git
                .run(&["log", "-z", "--format=%B", "--grep=^Aigit-Revert:", range])?;
        for msg in messages.split('\0') {
            undone.extend(git::trailers(msg, trailers::REVERT));
        }
    }

    let blocking = candidates
        .into_iter()
        .filter(|(sha, _, _)| !undone.contains(sha))
        .map(|(sha, change, subject)| {
            let title = if subject.trim().is_empty() {
                titles.get(&change).cloned().unwrap_or_default()
            } else {
                subject
            };
            json!({
                "commit": sha,
                "change": change,
                "title": title,
            })
        })
        .collect();
    Ok(blocking)
}

pub fn text(v: &Value) -> String {
    let e = &v["entry"];
    let what = match s(&e["kind"]) {
        "rollback" => format!("把主干退回到 {} 的内容", short(&e["to"])),
        _ => format!("撤回落地 {}", short(&e["reverts"])),
    };
    match s(&e["state"]) {
        "landed" => {
            let mut out = format!("已{what}，主干现在是 {}。", short(&v["main"]));
            if let Some(line) = crate::text::landing_mirror_line(&v["mirror"], false) {
                out.push('\n');
                out.push_str(&line);
            }
            out
        }
        "noop" => "主干里已经没有要退的内容。".to_string(),
        "waiting" => waiting_text(e),
        _ => format!("已排队，第 {} 号：{what}。", e["entry"]),
    }
}

#[cfg(test)]
mod tests {
    use super::{is_revert_of, landing_change_id};

    #[test]
    fn landing_and_revert_trailer_parsers_reject_body_quotes_and_mixed_kinds() {
        let valid_landing = "add feature\n\nAigit-Change: 91c0852dabcdef01\nAigit-Version: 1111111111111111111111111111111111111111\n";
        assert_eq!(
            landing_change_id(valid_landing).as_deref(),
            Some("91c0852dabcdef01")
        );

        let body_quote = "discuss change\n\nAigit-Change: 91c0852dabcdef01\nAigit-Version: 1111111111111111111111111111111111111111\n\nplain trailing paragraph\n";
        assert_eq!(landing_change_id(body_quote), None);

        let mixed =
            "bad\n\nAigit-Change: 91c0852dabcdef01\nAigit-Version: 1111\nAigit-Revert: 2222\n";
        assert_eq!(landing_change_id(mixed), None);
        assert!(!is_revert_of(mixed, "2222"));

        let valid_revert = "undo\n\nAigit-Revert: b4caa0f411111111\n";
        assert!(is_revert_of(valid_revert, "b4caa0f411111111"));
        assert!(!is_revert_of(valid_revert, "other"));

        let valid_rollback = "yield\n\nAigit-Rollback: 0000\nAigit-Rollback-Upto: 1111\nAigit-Revert: b4caa0f411111111\nAigit-Revert: c5dbb10522222222\n";
        assert!(is_revert_of(valid_rollback, "b4caa0f411111111"));
        assert!(is_revert_of(valid_rollback, "c5dbb10522222222"));
    }
}
