//! Work-directory `aigit land`, plus shared formatting of rejected/unlanded
//! queue entries (`not_landed`, `rejection`).
use super::kick::RUNNER_LOCK;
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
        "hook" => format!("{what}被拒：hook 不放行。{msg}"),
        "error" => format!("{what}被拒：处理时出错（{msg}）。可以再试一次"),
        _ if !msg.is_empty() => format!("{what}被拒：{msg}"),
        other => format!("{what}被拒：{other}"),
    }
}

/// Result of `aigit land`: JSON report, exit code, and optional default change
/// title used as the trunk commit message when neither `-m`, `--title`, nor a
/// local commit message supplied one.
pub struct LandResult {
    pub report: Value,
    pub code: i32,
    pub default_title: Option<String>,
}

fn settle_land_entry(
    center: &Center,
    wd: &mut WorkDir,
    entry: Value,
    default_title: Option<String>,
) -> Result<LandResult> {
    match entry["state"].as_str().unwrap_or("") {
        "landed" | "noop" => match sync(center, wd, false, &Describe::default()) {
            Ok(work) => Ok(LandResult {
                report: json!({"entry": entry, "work": work}),
                code: 0,
                default_title,
            }),
            // It did land. Only this directory could not catch up: say both.
            Err(e) => {
                let report =
                    json!({"entry": entry, "work": Value::Null, "work_error": e.to_json()});
                Ok(LandResult {
                    report,
                    code: 0,
                    default_title,
                })
            }
        },
        _ => {
            let why = rejection(&entry);
            let (report, code) = not_landed(entry, "落地请求", why)?;
            Ok(LandResult {
                report,
                code,
                default_title: None,
            })
        }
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
) -> Result<LandResult> {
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
        None => default_commit_message(
            center,
            wd,
            before["main"].as_str(),
            before["status"]["last_landed"]["head"].as_str(),
        )?
        .unwrap_or_default(),
    };
    let default_title =
        (message.is_none() && describe.title.is_none() && enqueue_message.is_empty())
            .then(|| {
                before["status"]["change"]["title"]
                    .as_str()
                    .unwrap_or("")
                    .to_string()
            })
            .filter(|t| !t.is_empty());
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
        return Ok(LandResult {
            report: json!({"entry": entry}),
            code: 0,
            default_title,
        });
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
    settle_land_entry(center, wd, entry, default_title)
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
/// `aigit land` invocation: if the version being landed matches `HEAD`'s tree
/// (no uncommitted edits and no untracked non-ignored files), walk back from
/// `HEAD` for the newest non-merge commit (`parents < 2`) not reachable from
/// `base`, `main`, or an earlier landed boundary (`last_landed.head` / clean
/// `Aigit-Catch-Up` merge whose tree already matched its main parent), and
/// return its full message with git comment lines stripped.
///
/// Follows `aigit-agent`'s `record::own_commit_subject`
/// (`aigit-plus/aigit-agent/src/core/record.rs`), skipping all merge commits
/// (both aigit catch-up merges and user conflict-resolution merges) so manual
/// `aigit land` and automatic plugin landing pick the same commit.
fn default_commit_message(
    center: &Center,
    wd: &WorkDir,
    main: Option<&str>,
    landed_head: Option<&str>,
) -> Result<Option<String>> {
    let (Some(tree), Some(base)) = (wd.state.last_tree.as_deref(), wd.state.last_base.as_deref())
    else {
        return Ok(None);
    };
    let head = wd.head()?;
    let info = center.git.commit_info(&head)?;
    if info.tree != tree
        || head == base
        || main == Some(head.as_str())
        || landed_head == Some(head.as_str())
    {
        return Ok(None);
    }
    let message = if info.parents.len() < 2
        && !center.git.is_ancestor(&head, base)?
        && match main {
            Some(m) if m != base => !center.git.is_ancestor(&head, m)?,
            _ => true,
        }
        && match landed_head.filter(|lh| !lh.is_empty() && *lh != base && Some(*lh) != main) {
            Some(lh) => !center.git.is_ancestor(&head, lh)?,
            None => true,
        } {
        info.message
    } else {
        let Some(sha) = newest_own_commit(&center.git, &info, base, main, landed_head)? else {
            return Ok(None);
        };
        center.git.commit_info(&sha)?.message
    };
    let comment = comment_prefix(&wd.git);
    let cleaned = strip_git_comments(&message, &comment);
    Ok((!cleaned.is_empty()).then_some(cleaned))
}

fn newest_own_commit(
    git: &Git,
    head: &CommitInfo,
    base: &str,
    main: Option<&str>,
    landed_head: Option<&str>,
) -> Result<Option<String>> {
    let clean_stop = clean_catch_up_stop(git, head, base, main)?;
    let mut args = vec![
        "rev-list",
        "--no-merges",
        "-n",
        "1",
        &head.sha,
        "--not",
        base,
    ];
    if let Some(m) = main
        && m != base
    {
        args.push(m);
    }
    if let Some(lh) = landed_head.filter(|s| !s.is_empty())
        && lh != base
        && Some(lh) != main
    {
        args.push(lh);
    }
    if let Some(stop) = clean_stop.as_deref() {
        args.push(stop);
    }
    let out = git.run(&args)?;
    let sha = out.trim();
    Ok((!sha.is_empty()).then(|| sha.to_string()))
}

/// First clean `Aigit-Catch-Up` merge along `head`'s first-parent chain whose
/// tree already matched its `main` parent (a closed prior landing boundary,
/// matching `report::commits_under_catch_up`), so walking past a fresh merge
/// commit never picks up commits from an already-landed earlier change.
fn clean_catch_up_stop(
    git: &Git,
    head: &CommitInfo,
    base: &str,
    main: Option<&str>,
) -> Result<Option<String>> {
    let mut cur = head.sha.clone();
    let mut first = Some(head);
    loop {
        if cur == base || git.is_ancestor(&cur, base)? {
            return Ok(None);
        }
        if let Some(m) = main
            && m != base
            && (cur == m || git.is_ancestor(&cur, m)?)
        {
            return Ok(None);
        }
        let owned;
        let info = match first.take() {
            Some(i) => i,
            None => {
                owned = git.commit_info(&cur)?;
                &owned
            }
        };
        if info.parents.len() == 2
            && info
                .trailers(trailers::CATCH_UP)
                .iter()
                .any(|v| v == &info.parents[1])
            && git.tree_of(&info.parents[1]).ok().as_deref() == Some(info.tree.as_str())
            && (git.is_ancestor(&info.parents[1], base)?
                || main.is_some_and(|m| git.is_ancestor(&info.parents[1], m).unwrap_or(false)))
        {
            return Ok(Some(info.sha.clone()));
        }
        let Some(p1) = info.parents.first() else {
            return Ok(None);
        };
        cur = p1.clone();
    }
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
