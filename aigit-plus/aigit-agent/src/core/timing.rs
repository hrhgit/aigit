//! When to land. Five signals, each landing the version of its own moment:
//! the turn really ended; a commit left the directory clean; a verification
//! command passed with the version unchanged; the agent moved on to a new
//! place; ten steps in a row did not touch the files written since the
//! last landing. Landing asks the kernel for one exact version
//! (`enqueue` with `version`), so whatever is written afterwards stays out.

use super::conflict;
use super::look::Look;
use super::place::Place;
use super::run::{Aigit, MAIN_REF, git, now};
use super::state::{DirState, RejectedLanding, Request};
use super::word::{CORE, Word};
use super::words;
use serde_json::json;
use std::time::{Duration, Instant};

/// The key of the todo on a landing that did not land.
pub const LAND_FAILED: &str = "land-failed";
/// The key of the non-blocking note on a landing that failed from an
/// environment or hook-infrastructure fault.
pub const LAND_ENV: &str = "land-env";
/// Prefix of keys for queue-alarm todos (`queue-alarm:<entry>`).
pub const QUEUE_ALARM_PREFIX: &str = "queue-alarm:";

pub fn queue_alarm_key(entry: i64) -> String {
    format!("{QUEUE_ALARM_PREFIX}{entry}")
}

/// Remove every queue-alarm word held for this directory.
pub fn withdraw_queue_alarms(state: &mut DirState) {
    state
        .inbox
        .words
        .retain(|w| !(w.from == CORE && w.key.starts_with(QUEUE_ALARM_PREFIX)));
}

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
    if asked || same_rejected || same_as_main(place, look, version) {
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

/// Whether a queue entry has reached a terminal state.
fn entry_done(entry: &serde_json::Value) -> bool {
    matches!(
        entry["state"].as_str(),
        Some("landed" | "rejected" | "noop" | "canceled")
    )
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
    if first.as_ref().is_ok_and(entry_done) || limit.is_zero() {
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
            .is_ok_and(entry_done)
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
                        .is_ok_and(entry_done)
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
            .is_ok_and(entry_done)
        {
            return;
        }
    }
}

/// Why a landing request ended as it did: the words of whoever refused
/// it (and who that was), else aigit's reason code.
pub fn why(entry: &serde_json::Value) -> String {
    let detail = &entry["detail"];
    let message = detail["message"].as_str().unwrap_or("").trim();
    let reason = entry["reason"].as_str().unwrap_or("");
    match (detail["by"].as_str(), message.is_empty()) {
        (_, true) => reason.to_string(),
        (Some(by), false) => format!("{by}：{message}"),
        (None, false) => message.to_string(),
    }
}

/// Build the `land-failed` todo for a request that ended as `rejected` or
/// `canceled`.
pub fn fail_word(request: &Request, state_name: &str, reason: &str) -> Word {
    let reason = if reason.is_empty() {
        state_name
    } else {
        reason
    };
    let text = format!(
        "{}\n{}",
        words::not_landed(&request.signal),
        words::quoted(reason)
    );
    Word::new(CORE, LAND_FAILED, true, request.files.clone(), text)
}

/// Whether a rejected landing was caused by an environment / infrastructure /
/// hook-execution fault that the agent cannot fix by editing repository code.
pub fn is_env_fault(reason_code: &str, message: &str) -> bool {
    if matches!(reason_code, "error" | "missing" | "main_moved") {
        return true;
    }
    if reason_code != "hook" {
        return false;
    }
    let body = strip_program_prefix(message.trim());
    const HOOK_INFRA_PREFIXES: &[&str] = &[
        "hook 无法启动：",
        "hooks/pre-land 不见了",
        "没有找到程序 ",
        "配置 aigit.preLand 里的名字 ",
        "hook 超时",
        "hook 的输出超过 ",
        "hook 的回答里 decision 是 ",
    ];
    HOOK_INFRA_PREFIXES.iter().any(|p| body.starts_with(p))
}

fn strip_program_prefix(msg: &str) -> &str {
    let Some((prefix, rest)) = msg.split_once('：') else {
        return msg;
    };
    if prefix.starts_with("aigit-") || prefix.starts_with("hooks/") {
        rest.trim_start()
    } else {
        msg
    }
}

/// Handle a terminal rejected/canceled landing uniformly for both `results`
/// and `on-event`:
/// - `canceled` with `reason == "replaced"` (superseded by a newer version) is
///   not an error and is ignored.
/// - Environment / hook-startup faults raise a `land_env` status alarm, emit
///   a one-time notice (stderr at turn end; non-blocking note mid-turn), and
///   never block `Stop`.
/// - Actionable hook denials (`cargo fmt`, lint, tests) hang `land-failed` as
///   a todo so `Stop` blocks once, while recording `last_rejected` to prevent
///   re-enqueueing the identical `(version, main)`.
pub fn handle_terminal_failure(
    state: &mut DirState,
    request: &Request,
    state_name: &str,
    reason_code: &str,
    why_text: &str,
    main_commit: Option<&str>,
    from_turn_end: bool,
) {
    if state_name == "canceled" && reason_code == "replaced" {
        return;
    }
    let shown = if why_text.is_empty() {
        if reason_code.is_empty() {
            state_name
        } else {
            reason_code
        }
    } else {
        why_text
    };
    let env_fault = state_name == "rejected" && is_env_fault(reason_code, why_text);
    if state_name == "rejected" {
        let main = main_commit
            .filter(|s| !s.is_empty())
            .or(state.repo.main.as_deref())
            .unwrap_or("")
            .to_string();
        state.landing.last_rejected = Some(RejectedLanding {
            version: request.version.clone(),
            main,
            reason: shown.to_string(),
            env_fault,
        });
    }
    if env_fault {
        state.raise("land_env", words::alarm_land_env(shown));
        state.withdraw(CORE, LAND_FAILED);
        if from_turn_end {
            eprintln!("aigit-agent: 落地因环境故障被退回（{shown}），已记入警报，先放行回合结束");
        } else if !request.files.is_empty() {
            let note = Word::new(
                CORE,
                LAND_ENV,
                false,
                request.files.clone(),
                words::land_env_note(shown),
            );
            state.put(note, false);
        }
    } else {
        state.clear_alarm("land_env");
        state.withdraw(CORE, LAND_ENV);
        state.put(fail_word(request, state_name, shown), false);
    }
}

/// Clear rejection tracking and environment-fault alarm once a landing succeeds.
pub fn clear_landing_failures(state: &mut DirState) {
    state.landing.last_rejected = None;
    state.clear_alarm("land_env");
    state.withdraw(CORE, LAND_FAILED);
    state.withdraw(CORE, LAND_ENV);
}

/// Deal with finished landings. Landed: nothing is said, and an earlier
/// failure is taken back. Not landed: classified into actionable rejection
/// vs environment fault (`handle_terminal_failure`). Any queue alarm for a
/// finished entry is withdrawn.
pub fn results(state: &mut DirState, aigit: &Aigit, look: Option<&Look>) {
    results_with_mode(state, aigit, look, false);
}

/// Same as [`results`], with `from_turn_end` indicating this check ran at the
/// end of a turn right after `wait`.
pub fn results_with_mode(
    state: &mut DirState,
    aigit: &Aigit,
    look: Option<&Look>,
    from_turn_end: bool,
) {
    let requests = std::mem::take(&mut state.landing.requests);
    let mut seen_entries = Vec::with_capacity(requests.len());
    for request in requests {
        seen_entries.push(request.entry);
        let known = look
            .and_then(|l| l.queue.as_ref())
            .filter(|(entry, _, _)| *entry == request.entry)
            .map(|(_, st, _)| st.clone());
        let fetched = match known {
            Some(st) if !matches!(st.as_str(), "rejected" | "canceled") => {
                (st, String::new(), String::new(), None)
            }
            _ => fetch_entry_outcome(aigit, request.entry),
        };
        let (st, reason_code, reason_text, entry_main) = fetched;
        match st.as_str() {
            "landed" => {
                state.landing.handled_entry = state.landing.handled_entry.max(request.entry);
                clear_landing_failures(state);
                state.withdraw(CORE, &queue_alarm_key(request.entry));
            }
            "noop" => {
                state.landing.handled_entry = state.landing.handled_entry.max(request.entry);
                state.withdraw(CORE, &queue_alarm_key(request.entry));
            }
            "rejected" | "canceled" => {
                state.landing.handled_entry = state.landing.handled_entry.max(request.entry);
                state.withdraw(CORE, &queue_alarm_key(request.entry));
                let main_ref = entry_main
                    .as_deref()
                    .or_else(|| look.and_then(|l| l.main.as_deref()));
                handle_terminal_failure(
                    state,
                    &request,
                    &st,
                    &reason_code,
                    &reason_text,
                    main_ref,
                    from_turn_end,
                );
            }
            _ => state.landing.requests.push(request),
        }
    }
    reconcile_queue_from_look(state, aigit, look, &seen_entries, from_turn_end);
    clear_finished_queue_alarms(state, aigit, look);
}

fn fetch_entry_outcome(aigit: &Aigit, entry: i64) -> (String, String, String, Option<String>) {
    match aigit.request(&json!({"op": "entry", "entry": entry})) {
        Ok(e) => (
            e["state"].as_str().unwrap_or("").to_string(),
            e["reason"].as_str().unwrap_or("").to_string(),
            why(&e),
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
    seen_entries: &[i64],
    from_turn_end: bool,
) {
    let Some((entry, st, version)) = look.and_then(|l| l.queue.as_ref()) else {
        return;
    };
    if *entry <= state.landing.handled_entry || seen_entries.contains(entry) {
        return;
    }
    match st.as_str() {
        "landed" | "noop" => {
            state.landing.handled_entry = state.landing.handled_entry.max(*entry);
            if st == "landed" {
                clear_landing_failures(state);
            }
            state.withdraw(CORE, &queue_alarm_key(*entry));
        }
        "rejected" | "canceled" => {
            let (_, reason_code, reason_text, entry_main) = fetch_entry_outcome(aigit, *entry);
            state.landing.handled_entry = state.landing.handled_entry.max(*entry);
            state.withdraw(CORE, &queue_alarm_key(*entry));
            let recovered_req = Request {
                entry: *entry,
                version: version.clone(),
                signal: String::new(),
                at: now(),
                files: state.landing.batch.clone(),
            };
            let main_ref = entry_main
                .as_deref()
                .or_else(|| look.and_then(|l| l.main.as_deref()));
            handle_terminal_failure(
                state,
                &recovered_req,
                st,
                &reason_code,
                &reason_text,
                main_ref,
                from_turn_end,
            );
        }
        _ => {}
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
            Some((entry, st, _)) if *entry == id => entry_done(&json!({"state": st})),
            _ => match aigit.request(&json!({"op": "entry", "entry": id})) {
                Ok(e) => entry_done(&e),
                Err(e) if e.starts_with("not_found") => true,
                Err(_) => false,
            },
        };
        if done {
            state.withdraw(CORE, &key);
        }
    }
}
