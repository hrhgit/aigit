//! Work-directory `aigit land`, plus shared formatting of rejected/unlanded
//! queue entries (`not_landed`, `rejection`).
use super::runner::RUNNER_LOCK;
use super::sync::sync;
use super::{Describe, WorkDir, ask, strings, text, view};
use crate::center::Center;
use crate::wait::{self, WaitOpts, WaitOutcome};
use aigit_core::error::{Error, Result, err};
use aigit_core::git::{CommitInfo, Git};
use aigit_core::platform::{self, test_pause};
use aigit_core::trailers;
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
/// 2: manual waiting).
pub fn land(
    center: &Center,
    wd: &mut WorkDir,
    message: Option<&str>,
    wait_done: bool,
    describe: &Describe,
) -> Result<(Value, i32)> {
    if wait_done {
        platform::check_not_held(&center.lock_path(RUNNER_LOCK))?;
    }
    let before = sync(center, wd, false, describe)?;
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
    let enqueue_message = match message {
        Some(m) => m.to_string(),
        None if describe.title.is_some() => String::new(),
        None => default_commit_message(center, wd, before["main"].as_str())?.unwrap_or_default(),
    };
    wd.pause("land")?;
    let entry = match ask(
        center,
        json!({"op": "enqueue", "change": change, "version": version, "message": enqueue_message}),
    ) {
        Ok(entry) => view::cli_entry(&entry),
        Err(e) => {
            wd.clear_pause();
            return Err(e);
        }
    };
    if !wait_done {
        wd.clear_pause();
        return Ok((json!({"entry": entry}), 0));
    }
    let state = entry["state"].as_str().unwrap_or("");
    let entry = if state == "queued" {
        let id = entry["entry"].as_i64().unwrap_or(0);
        let waited = wait::entry(center, id, WaitOpts::default());
        test_pause("work_landed");
        wd.resume(center)?;
        match waited? {
            WaitOutcome::Done(e) | WaitOutcome::TimedOut(e) => e,
        }
    } else {
        test_pause("work_landed");
        wd.resume(center)?;
        entry
    };
    match entry["state"].as_str().unwrap_or("") {
        "landed" | "noop" => match sync(center, wd, false, &Describe::default()) {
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

/// Default landing message when neither `-m` nor `--title` was given on this
/// `aigit land` invocation: if the version being landed matches `HEAD` exactly
/// (no uncommitted edits and no untracked non-ignored files) and `HEAD` is a
/// commit made in this directory after its baseline, return `HEAD`'s full
/// message with git comment lines stripped.
///
/// The "own commit" rule follows `aigit-agent`'s `record::is_catch_up_merge`
/// (`aigit-plus/aigit-agent/src/core/record.rs`, referenced alongside
/// `record::own_commit_subject`): catch-up merges created by aigit itself
/// (`Aigit-Catch-Up` matching the second parent) do not count, while
/// user-committed conflict-resolution merges do count.
fn default_commit_message(
    center: &Center,
    wd: &WorkDir,
    main: Option<&str>,
) -> Result<Option<String>> {
    let (Some(tree), Some(base)) = (wd.state.last_tree.as_deref(), wd.state.last_base.as_deref())
    else {
        return Ok(None);
    };
    let head = wd.head()?;
    if head == base || center.git.is_ancestor(&head, base)? {
        return Ok(None);
    }
    if let Some(main) = main
        && (head == main || center.git.is_ancestor(&head, main)?)
    {
        return Ok(None);
    }
    let info = center.git.commit_info(&head)?;
    if info.tree != tree || is_catch_up_merge(&info) {
        return Ok(None);
    }
    let comment = comment_prefix(&wd.git);
    let cleaned = strip_git_comments(&info.message, &comment);
    Ok((!cleaned.is_empty()).then_some(cleaned))
}

fn is_catch_up_merge(info: &CommitInfo) -> bool {
    info.parents.len() == 2
        && info
            .trailers(trailers::CATCH_UP)
            .iter()
            .any(|v| v == &info.parents[1])
}

fn comment_prefix(git: &Git) -> String {
    let configured = git
        .config("core.commentString")
        .ok()
        .flatten()
        .or_else(|| git.config("core.commentChar").ok().flatten());
    match configured.as_deref() {
        Some(s) if !s.is_empty() && s != "auto" => s.to_string(),
        _ => "#".to_string(),
    }
}

/// Strip git comment lines and collapse blank lines / trailing whitespace
/// like `git stripspace -s` (without trailing newline).
fn strip_git_comments(message: &str, comment: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut blank = false;
    for raw in message.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.starts_with(comment) {
            continue;
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            if !out.is_empty() {
                blank = true;
            }
            continue;
        }
        if blank {
            out.push("");
            blank = false;
        }
        out.push(trimmed);
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::strip_git_comments;

    #[test]
    fn strip_git_comments_matches_stripspace() {
        assert_eq!(
            strip_git_comments("title\n\nbody\n\n# Conflicts:\n#\tfoo.txt\n", "#"),
            "title\n\nbody"
        );
        assert_eq!(
            strip_git_comments("title\n\n  # indented\n# col0\nbody\n", "#"),
            "title\n\n  # indented\nbody"
        );
        assert_eq!(strip_git_comments("# only comment\n# line 2\n", "#"), "");
        assert_eq!(strip_git_comments("p1\n\n# c1\n\np2\n", "#"), "p1\n\np2");
        assert_eq!(strip_git_comments("a\n# c\nb\n", "#"), "a\nb");
        assert_eq!(
            strip_git_comments("title   \r\n\r\n; custom\r\nbody \t\r\n\r\n", ";"),
            "title\n\nbody"
        );
    }
}
