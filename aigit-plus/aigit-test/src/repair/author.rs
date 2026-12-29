//! Address a landing's original session. A queue acceptance alone does not
//! show that the host received the work.

use super::{Repair, author_address, handoff};
use crate::config::Config;
use crate::git::{Repo, trailers};
use crate::{Result, notify, now};
use aigit_plugin_kit::center;
use aigit_plugin_kit::tell::TellRecipient;
use serde_json::Value;
use std::path::Path;

pub(super) enum Route {
    Wait,
    Told {
        dir: String,
        pending: bool,
        sent: bool,
    },
    Resume(String),
    Unavailable,
}

pub(super) fn remote(repo: &Repo, config: &Config, commit: &str) -> bool {
    change(repo, commit).is_some_and(|change| {
        notify::dir_of(repo, &change).is_err_and(|miss| miss.belongs_elsewhere(config))
    })
}

fn change(repo: &Repo, commit: &str) -> Option<String> {
    trailers(&repo.commit_message(commit).ok()?, "Aigit-Change").pop()
}

pub(super) fn dir(repo: &Repo, commit: &str) -> Option<String> {
    notify::dir_of(repo, &change(repo, commit)?).ok()
}

pub(super) fn route(repo: &Repo, job: &Repair, key: &str, main: &str, text: &str) -> Result<Route> {
    let address = author_address(repo, &job.origin);
    let Some((host, session)) = address.as_deref().and_then(|a| a.split_once('/')) else {
        return Ok(Route::Unavailable);
    };
    let Some(dir) = dir(repo, &job.origin) else {
        return Ok(Route::Unavailable);
    };
    let path = Path::new(&dir);
    let status = center::command_json(path, &["agent", "status"])?;
    let current = session_status(&status, &dir, host, session);
    let turns = center::command_json(path, &["agent", "turns"])?;
    let turn = turns["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .rfind(|turn| turn["agent"] == host && turn["session"] == session && turn["dir"] == dir);
    if turn.is_some_and(|t| matches!(t["state"].as_str(), Some("running" | "waiting")))
        && current.is_none_or(|s| s["session_ended"].is_null())
    {
        return Ok(Route::Wait);
    }
    let Some(current) = current.filter(|s| s["session_ended"].is_null()) else {
        if job.tell_pending
            || status["held"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|note| note["key"] == key)
        {
            // An already queued todo may have caused agent tell to create a
            // follow-up when the session ended. Keep that delivery in charge.
            return Ok(Route::Told {
                dir,
                pending: true,
                sent: false,
            });
        }
        withdraw(repo, job, key)?;
        return Ok(Route::Resume(address.unwrap()));
    };
    // When there is no turn evidence, an explicit idle observation also
    // suffices. A newly started or unobserved active session gets no note.
    if current["idle"].is_null()
        && !turn.is_some_and(|t| matches!(t["state"].as_str(), Some("done" | "failed")))
    {
        return Ok(Route::Wait);
    }

    if let Some(pending) = held(current, key)
        && (pending["wake_unconfirmed"] == true || pending["sent"] == true)
    {
        // The host may already have accepted the note. Leave it with its
        // original recipient until more evidence arrives.
        return Ok(Route::Told {
            dir,
            pending: true,
            sent: false,
        });
    }

    if repo.main_commit()?.as_deref() != Some(main) {
        return Ok(Route::Wait);
    }
    let before = now();
    let handoff = job.handoff.as_ref();
    let same =
        job.tell_dir.is_some() && (handoff.is_none() || job.told_handoff.as_deref() == Some(text));
    let anchor = handoff.is_none().then_some(main);
    let response = if same && held(current, key).is_none() {
        return Ok(Route::Told {
            dir,
            pending: false,
            sent: false,
        });
    } else if same && handoff.is_none() {
        center::command_json(path, &["agent", "tell", "--key", key, "--main", main])?
    } else if let Some(handoff) = handoff {
        let Some(answer) = handoff::send(
            repo,
            &dir,
            key,
            TellRecipient::Id(session),
            text,
            &handoff.paths,
            anchor,
        )?
        else {
            return Ok(Route::Unavailable);
        };
        answer
    } else {
        center::command_json(
            path,
            &[
                "agent", "tell", "--key", key, "--to", session, "--main", main, "--todo", "--text",
                text,
            ],
        )?
    };
    if response["waiting"] == true {
        let status = center::command_json(path, &["agent", "status"])?;
        let failed = session_status(&status, &dir, host, session).is_some_and(|s| {
            s["woken"]["ok"] == false
                && s["woken"]["at"].as_i64().is_some_and(|time| time >= before)
                && !s["idle"].is_null()
                && held(s, key).is_some_and(|note| {
                    note["main"].as_str() == anchor
                        && note["reason"] == "waiting"
                        && note["sent"] == false
                        && note["wake_unconfirmed"] == false
                })
        });
        if failed {
            clear(repo, &dir, key)?;
            return Ok(Route::Unavailable);
        }
    }
    Ok(Route::Told {
        dir,
        pending: response["waiting"] == true,
        sent: !same,
    })
}

fn session_status<'a>(
    status: &'a Value,
    dir: &str,
    host: &str,
    session: &str,
) -> Option<&'a Value> {
    status["dirs"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["dir"] == dir && s["agent"] == host && s["session"] == session)
}

fn held<'a>(status: &'a Value, key: &str) -> Option<&'a Value> {
    status["held"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|note| note["key"] == key)
}

pub(super) fn withdraw(repo: &Repo, job: &Repair, key: &str) -> Result<()> {
    if let Some(dir) = &job.tell_dir {
        clear(repo, dir, key)?;
    }
    Ok(())
}

pub(super) fn clear(repo: &Repo, dir: &str, key: &str) -> Result<()> {
    match notify::clear_key(repo, dir, key) {
        Ok(()) | Err("dir_gone" | "no_agent") => Ok(()),
        Err(code) => crate::err(code, "撤回作者的修复待办失败"),
    }
}
