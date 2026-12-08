//! When to land. Five signals, each landing the version of its own moment:
//! the turn really ended; a commit left the directory clean; a verification
//! command passed with the version unchanged; the agent moved on to a new
//! place; ten steps in a row did not touch the files written since the
//! last landing. Landing asks the kernel for one exact version
//! (`enqueue` with `version`), so whatever is written afterwards stays out.

use super::conflict;
use super::look::Look;
use super::outcome::{self, EntryOutcome, OutcomeApplied};
use super::place::Place;
use super::run::{Aigit, MAIN_REF, git, now};
use super::state::{DirState, Request};
use super::word::CORE;
use serde_json::json;
use std::time::{Duration, Instant};

pub use super::outcome::{
    LAND_ENV, LAND_FAILED, QUEUE_ALARM_PREFIX, clear_landing_failures, fail_word,
    handle_terminal_failure, is_env_fault, queue_alarm_key, why, withdraw_queue_alarms,
};

/// Command-line prefixes that verify: build, test, type check.
const CHECKS: &str = "
    cargo test, cargo check, cargo build, cargo clippy, cargo nextest, pytest,
    python -m pytest, python3 -m pytest, tox, npm test, npm run test, npm run build,
    npm run typecheck, npm run check, yarn test, yarn build, pnpm test, pnpm build, bun test,
    tsc, npx tsc, jest, npx jest, vitest, npx vitest, go test, go build, go vet, make test,
    make check, mvn test, mvn verify, gradle test, ./gradlew test, ./gradlew build,
    dotnet test, dotnet build, mypy, pyright, ctest";

/// Words that may come before the command itself.
fn is_wrapper(word: &str) -> bool {
    matches!(word, "env" | "time" | "nice" | "command" | "exec")
        || (word.contains('=') && !word.starts_with('-') && !word.starts_with('='))
}

/// Does this command line verify, with its exit status telling whether the
/// verification passed? Only the part whose status is the command's
/// (after the last `;` or line break) counts; `||` or a pipe after the
/// check makes the status someone else's.
pub fn is_check(command: &str, extra: &[String]) -> bool {
    let tail = command
        .rsplit(['\n', ';'])
        .find(|part| !part.trim().is_empty())
        .unwrap_or("");
    if tail.contains("||") {
        return false;
    }
    tail.split("&&").any(|segment| {
        if segment.contains('|') {
            return false;
        }
        let mut words: Vec<&str> = segment.split_whitespace().collect();
        while words.first().is_some_and(|w| is_wrapper(w)) {
            words.remove(0);
        }
        if words.first() == Some(&"timeout") {
            words.drain(..2.min(words.len()));
        }
        let starts = |prefix: &str| {
            let p: Vec<&str> = prefix.split_whitespace().collect();
            !p.is_empty() && words.len() >= p.len() && words[..p.len()] == p[..]
        };
        CHECKS.split(',').any(&starts) || extra.iter().any(|c| starts(c))
    })
}

/// What asking to land came to.
#[derive(Debug, PartialEq)]
pub enum Landing {
    /// In conflict with main: not asked; counted.
    Blocked,
    /// Nothing to land, or this version was asked for already.
    Nothing,
    /// Asked; the entry's number.
    Asked(i64),
}

/// The most files the first line of a landing not asked for by a commit
/// names: `dir：a、b、c 等 N 个文件`.
const LANDED_FILES: i64 = 3;

/// Ask to land `version` of the directory's change, for `signal`.
pub fn land(
    state: &mut DirState,
    place: &Place,
    aigit: &Aigit,
    look: &Look,
    version: &str,
    signal: &str,
    message: &str,
) -> Landing {
    let Some(change) = look.change.as_deref() else {
        return Landing::Nothing;
    };
    if conflict::blocked(state) {
        return Landing::Blocked;
    }
    let asked = state.landing.requests.iter().any(|r| r.version == version)
        || look.queue.as_ref().is_some_and(|(_, st, v)| {
            v == version && matches!(st.as_str(), "queued" | "asking" | "landing" | "landed")
        });
    let cur_main = look
        .main
        .as_deref()
        .or(state.repo.main.as_deref())
        .unwrap_or("");
    let same_rejected =
        state.landing.last_rejected.as_ref().is_some_and(|rej| {
            rej.version == version && !cur_main.is_empty() && rej.main == cur_main
        });
    if asked || same_rejected {
        return Landing::Nothing;
    }
    if same_as_main(place, look, version) {
        state.landing.landed_version = Some(version.to_string());
        return Landing::Nothing;
    }
    let mut req =
        json!({"op": "enqueue", "change": change, "version": version, "message": message});
    // A landing not asked for by a commit names the files it changes on
    // main; aigit counts them as it makes the candidate (`files`).
    if signal != "commit" {
        req["files"] = json!(LANDED_FILES);
    }
    let Ok(entry) = aigit.request(&req) else {
        return Landing::Nothing;
    };
    let Some(id) = entry["entry"].as_i64() else {
        return Landing::Nothing;
    };
    state.landing.requests.retain(|r| r.entry != id);
    state.landing.requests.push(Request {
        entry: id,
        version: version.to_string(),
        signal: signal.to_string(),
        at: now(),
        files: state.landing.batch.clone(),
    });
    state.landing.idle_steps = 0;
    Landing::Asked(id)
}

/// The version holds exactly what main holds: nothing to land.
fn same_as_main(place: &Place, look: &Look, version: &str) -> bool {
    let main = look.main.as_deref().unwrap_or(MAIN_REF);
    let (ours, main) = (format!("{version}^{{tree}}"), format!("{main}^{{tree}}"));
    git(&place.root, &["rev-parse", &ours, &main]).is_ok_and(|out| {
        let trees: Vec<&str> = out.lines().collect();
        trees.len() == 2 && trees[0] == trees[1]
    })
}

/// Event kinds irrelevant when establishing a wait cursor for a landing entry.
const WAIT_EXCLUDED_EVENTS: &[&str] = &[
    "main_advanced",
    "landings_dropped",
    "reverted",
    "branch_apart",
    "version",
    "conflict_found",
    "conflict_cleared",
];

/// Latest event sequence number for `change`, skipping noisy global events and
/// bounding pagination by `until` so large histories cannot overrun `turnEndWait`.
fn latest_seq(aigit: &Aigit, change: &str, until: Instant) -> Option<i64> {
    let mut since = 0i64;
    loop {
        if Instant::now() >= until {
            return None;
        }
        let out = aigit
            .request(&json!({
                "op": "events",
                "change": change,
                "since": since,
                "limit": 1000,
                "exclude": WAIT_EXCLUDED_EVENTS,
            }))
            .ok()?;
        let next = out["next"].as_i64().unwrap_or(since);
        let count = out["events"].as_array().map_or(0, Vec::len);
        if count < 1000 || next <= since {
            return Some(next);
        }
        since = next;
    }
}

/// Wait up to `limit` for a landing to finish. Uses `aigit events --wait` when
/// waiting >= 1s so turn-end waiting does not spawn 10 processes/sec.
pub fn wait(aigit: &Aigit, entry: i64, limit: Duration) {
    let until = Instant::now() + limit;
    let first = aigit.request(&json!({"op": "entry", "entry": entry}));
    if first.as_ref().is_ok_and(outcome::entry_done) || limit.is_zero() {
        return;
    }
    let change = first
        .as_ref()
        .ok()
        .and_then(|e| e["change"].as_str())
        .map(str::to_owned);
    let mut cursor = change.and_then(|c| {
        let seq = latest_seq(aigit, &c, until)?;
        Some((c, seq))
    });
    if cursor.is_some()
        && aigit
            .request(&json!({"op": "entry", "entry": entry}))
            .as_ref()
            .is_ok_and(outcome::entry_done)
    {
        return;
    }

    loop {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return;
        }
        if let Some((change, since)) = cursor.as_mut()
            && remaining >= Duration::from_secs(1)
        {
            let wait_secs = remaining.as_secs().min(30);
            let since_str = since.to_string();
            let wait_str = wait_secs.to_string();
            match aigit.json(&[
                "events",
                "--change",
                change.as_str(),
                "--since",
                &since_str,
                "--wait",
                &wait_str,
            ]) {
                Ok(ev) => {
                    *since = ev["next"].as_i64().unwrap_or(*since);
                    if aigit
                        .request(&json!({"op": "entry", "entry": entry}))
                        .as_ref()
                        .is_ok_and(outcome::entry_done)
                    {
                        return;
                    }
                    continue;
                }
                Err(_) => {
                    cursor = None;
                }
            }
        }
        std::thread::sleep(remaining.min(Duration::from_millis(200)));
        if aigit
            .request(&json!({"op": "entry", "entry": entry}))
            .as_ref()
            .is_ok_and(outcome::entry_done)
        {
            return;
        }
    }
}

/// Deal with finished landings. Landed: nothing is said, and an earlier
/// failure is taken back. Not landed: classified into actionable rejection
/// vs environment fault via `outcome::apply_entry_outcome`. Any queue alarm
/// for a finished entry is withdrawn.
pub fn results(state: &mut DirState, aigit: &Aigit, look: Option<&Look>) {
    let _ = results_with_mode(state, aigit, look, false);
}

/// Same as [`results`], with `from_turn_end` indicating this check ran at the
/// end of a turn right after `wait`. Returns `true` if a `land_env` notice was
/// printed directly on stderr during this check.
pub fn results_with_mode(
    state: &mut DirState,
    aigit: &Aigit,
    look: Option<&Look>,
    from_turn_end: bool,
) -> bool {
    let entries: Vec<(i64, String)> = state
        .landing
        .requests
        .iter()
        .map(|r| (r.entry, r.version.clone()))
        .collect();
    let mut printed_env_fault = false;
    for (entry_id, version) in &entries {
        let known = look
            .and_then(|l| l.queue.as_ref())
            .filter(|(entry, _, _)| entry == entry_id)
            .map(|(_, st, _)| st.clone());
        let (st, reason_code, reason_text, entry_main) = match known {
            Some(st) if !matches!(st.as_str(), "rejected" | "canceled") => {
                (st, String::new(), String::new(), None)
            }
            _ => fetch_entry_outcome(aigit, *entry_id),
        };
        let main_ref = entry_main
            .as_deref()
            .or_else(|| look.and_then(|l| l.main.as_deref()));
        let applied = apply_fetched_outcome(
            state,
            *entry_id,
            &st,
            Some(version.as_str()),
            &reason_code,
            &reason_text,
            main_ref,
            from_turn_end,
        );
        if from_turn_end && applied.env_fault {
            printed_env_fault = true;
        }
    }
    if reconcile_queue_from_look(state, aigit, look, from_turn_end).env_fault && from_turn_end {
        printed_env_fault = true;
    }
    clear_finished_queue_alarms(state, aigit, look);
    printed_env_fault
}

#[allow(clippy::too_many_arguments)]
fn apply_fetched_outcome(
    state: &mut DirState,
    entry_id: i64,
    st: &str,
    version: Option<&str>,
    reason_code: &str,
    reason_text: &str,
    main_ref: Option<&str>,
    from_turn_end: bool,
) -> OutcomeApplied {
    let entry_outcome = match st {
        "landed" => EntryOutcome::Landed { version },
        "noop" => EntryOutcome::Noop { version },
        "rejected" => EntryOutcome::Rejected {
            version,
            reason_code,
            why_text: reason_text,
            main_commit: main_ref,
        },
        "canceled" => EntryOutcome::Canceled {
            version,
            reason_code,
            why_text: reason_text,
        },
        _ => return OutcomeApplied::default(),
    };
    outcome::apply_entry_outcome(
        state,
        Some(entry_id),
        entry_outcome,
        |_| Vec::new(),
        from_turn_end,
    )
}

fn fetch_entry_outcome(aigit: &Aigit, entry: i64) -> (String, String, String, Option<String>) {
    match aigit.request(&json!({"op": "entry", "entry": entry})) {
        Ok(e) => (
            e["state"].as_str().unwrap_or("").to_string(),
            e["reason"].as_str().unwrap_or("").to_string(),
            outcome::why(&e),
            e["detail"]["main"].as_str().map(str::to_string),
        ),
        Err(e) if e.starts_with("not_found") => {
            ("canceled".into(), String::new(), String::new(), None)
        }
        Err(_) => (String::new(), String::new(), String::new(), None),
    }
}

/// Reconcile a terminal queue entry reported by the kernel even if
/// `state.requests` lost it (e.g. after a power cut or recovery).
fn reconcile_queue_from_look(
    state: &mut DirState,
    aigit: &Aigit,
    look: Option<&Look>,
    from_turn_end: bool,
) -> OutcomeApplied {
    let Some((entry, st, version)) = look.and_then(|l| l.queue.as_ref()) else {
        return OutcomeApplied::default();
    };
    if *entry <= state.landing.handled_entry {
        return OutcomeApplied::default();
    }
    match st.as_str() {
        "landed" | "noop" => apply_fetched_outcome(
            state,
            *entry,
            st,
            Some(version.as_str()),
            "",
            "",
            None,
            from_turn_end,
        ),
        "rejected" | "canceled" => {
            let (_, reason_code, reason_text, entry_main) = fetch_entry_outcome(aigit, *entry);
            let main_ref = entry_main
                .as_deref()
                .or_else(|| look.and_then(|l| l.main.as_deref()));
            apply_fetched_outcome(
                state,
                *entry,
                st,
                Some(version.as_str()),
                &reason_code,
                &reason_text,
                main_ref,
                from_turn_end,
            )
        }
        _ => OutcomeApplied::default(),
    }
}

/// Withdraw any `queue-alarm:<entry>` word whose entry is no longer in
/// `state.requests` (e.g., enqueued outside hooks) and has reached a terminal
/// state.
fn clear_finished_queue_alarms(state: &mut DirState, aigit: &Aigit, look: Option<&Look>) {
    let extras: Vec<(String, i64)> = state
        .inbox
        .words
        .iter()
        .filter(|w| w.from == CORE && w.key.starts_with(QUEUE_ALARM_PREFIX))
        .filter_map(|w| {
            let id = w
                .key
                .strip_prefix(QUEUE_ALARM_PREFIX)?
                .parse::<i64>()
                .ok()?;
            (!state.landing.requests.iter().any(|r| r.entry == id)).then(|| (w.key.clone(), id))
        })
        .collect();
    for (key, id) in extras {
        let done = match look.and_then(|l| l.queue.as_ref()) {
            Some((entry, st, _)) if *entry == id => outcome::entry_done(&json!({"state": st})),
            _ => match aigit.request(&json!({"op": "entry", "entry": id})) {
                Ok(e) => outcome::entry_done(&e),
                Err(e) if e.starts_with("not_found") => true,
                Err(_) => false,
            },
        };
        if done {
            state.withdraw(CORE, &key);
        }
    }
}
