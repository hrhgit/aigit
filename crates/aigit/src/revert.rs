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
use std::collections::HashSet;
use std::path::Path;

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
        (None, Err(_)) if rev.is_some() => err("not_found", "主干上没有这次落地"),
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
    if !wait {
        return Ok((json!({"entry": entry}), 0));
    }
    let entry = if entry["state"].as_str() == Some("queued") {
        let id = entry["entry"].as_i64().unwrap_or(0);
        match wait::entry(center, id, WaitOpts::default())? {
            WaitOutcome::Done(e) | WaitOutcome::TimedOut(e) => e,
        }
    } else {
        entry
    };
    let main = center.git.ref_commit(MAIN)?;
    match s(&entry["state"]) {
        "landed" | "noop" => Ok((json!({"entry": entry, "main": main}), 0)),
        _ => {
            let why = rejection(&entry);
            let res = not_landed(entry.clone(), "请求", why);
            enrich_revert_conflict(center, &entry, main.as_deref(), res)
        }
    }
}

/// When a revert/rollback is rejected due to a conflict with later landings,
/// list the still-active landings after the target that touched `detail.paths`
/// (newest to oldest) in `data.blocking` and append a human-readable hint in
/// `data.detail`.
fn enrich_revert_conflict(
    center: &Center,
    entry: &Value,
    cur_main: Option<&str>,
    res: Result<(Value, i32)>,
) -> Result<(Value, i32)> {
    let Err(mut err) = res else {
        return res;
    };
    if entry["state"].as_str() != Some("rejected") || entry["reason"].as_str() != Some("conflict") {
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
    let blocking = find_blocking_landings(center, after, at_main, &paths);
    if !blocking.is_empty() {
        let mut detail = String::from("压在上面的落地（先撤最上面的那个）：");
        for item in &blocking {
            let sha: String = s(&item["commit"]).chars().take(8).collect();
            detail.push_str(&format!("\n  {sha} {}", s(&item["title"])));
        }
        err.data["detail"] = json!(detail);
    }
    err.data["blocking"] = json!(blocking);
    Err(err)
}

/// Find active landings (commits with `Aigit-Change`, excluding those already
/// reverted by a later commit in the same range) on `after..at_main`'s
/// first-parent line that touched any path in `paths`, newest to oldest.
fn find_blocking_landings(
    center: &Center,
    after: &str,
    at_main: &str,
    paths: &[String],
) -> Vec<Value> {
    if after.is_empty() || at_main.is_empty() || after == at_main || paths.is_empty() {
        return Vec::new();
    }
    let range = format!("{after}..{at_main}");
    let mut args = vec![
        "log",
        "-z",
        "--first-parent",
        "--format=%H%x1f%s%x1f%B",
        &range,
        "--",
    ];
    for p in paths {
        args.push(p.as_str());
    }
    let Ok(out) = center
        .git
        .run_env(&args, &[("GIT_LITERAL_PATHSPECS", "1")], None)
    else {
        return Vec::new();
    };
    let mut reverted: HashSet<String> = HashSet::new();
    let mut blocking = Vec::new();
    for rec in out.split('\0') {
        let rec = rec.trim_start_matches(['\n', '\r']);
        if rec.is_empty() {
            continue;
        }
        let mut parts = rec.splitn(3, '\x1f');
        let (Some(sha), Some(title), Some(body)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        for rev_target in git::trailers(body, trailers::REVERT) {
            reverted.insert(rev_target);
        }
        if reverted.contains(sha) {
            continue;
        }
        if let Some(change) = git::trailers(body, trailers::CHANGE).pop() {
            blocking.push(json!({
                "commit": sha,
                "change": change,
                "title": title.trim(),
            }));
        }
    }
    blocking
}

pub fn text(v: &Value) -> String {
    let e = &v["entry"];
    let what = match s(&e["kind"]) {
        "rollback" => format!("把主干退回到 {} 的内容", short(&e["to"])),
        _ => format!("撤回落地 {}", short(&e["reverts"])),
    };
    match s(&e["state"]) {
        "landed" => format!("已{what}，主干现在是 {}。", short(&v["main"])),
        "noop" => "主干里已经没有要退的内容。".to_string(),
        "waiting" => waiting_text(e),
        _ => format!("已排队，第 {} 号：{what}。", e["entry"]),
    }
}
