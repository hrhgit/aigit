//! When to land. Five signals, each landing the version of its own moment:
//! the turn really ended; a commit left the directory clean; a verification
//! command passed with the version unchanged; the agent moved on to a new
//! place; ten steps in a row did not touch the files written since the
//! last landing. Landing asks the kernel for one exact version
//! (`enqueue` with `version`), so whatever is written afterwards stays out.

use super::conflict;
use super::look::Look;
use super::place::Place;
use super::run::{Aigit, git, now};
use super::state::{DirState, Request};
use super::words;
use serde_json::json;
use std::time::{Duration, Instant};

/// Command-line prefixes that verify: build, test, type check.
const CHECKS: &[&str] = &[
    "cargo test",
    "cargo check",
    "cargo build",
    "cargo clippy",
    "cargo nextest",
    "pytest",
    "python -m pytest",
    "python3 -m pytest",
    "tox",
    "npm test",
    "npm run test",
    "npm run build",
    "npm run typecheck",
    "npm run check",
    "yarn test",
    "yarn build",
    "pnpm test",
    "pnpm build",
    "bun test",
    "tsc",
    "npx tsc",
    "jest",
    "npx jest",
    "vitest",
    "npx vitest",
    "go test",
    "go build",
    "go vet",
    "make test",
    "make check",
    "mvn test",
    "mvn verify",
    "gradle test",
    "./gradlew test",
    "./gradlew build",
    "dotnet test",
    "dotnet build",
    "mypy",
    "pyright",
    "ctest",
];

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
        CHECKS.iter().any(|c| starts(c)) || extra.iter().any(|c| starts(c))
    })
}

/// What asking to land came to.
#[derive(Debug, PartialEq)]
pub enum Landing {
    /// In conflict with main: not asked; reminded and counted.
    Blocked,
    /// Nothing to land, or this version was asked for already.
    Nothing,
    /// Asked; the entry's number.
    Asked(i64),
}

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
    let asked = state.requests.iter().any(|r| r.version == version)
        || look.queue.as_ref().is_some_and(|(_, st, v)| {
            v == version && matches!(st.as_str(), "queued" | "asking" | "landing" | "landed")
        });
    if asked || same_as_main(place, look, version) {
        return Landing::Nothing;
    }
    let req = json!({"op": "enqueue", "change": change, "version": version, "message": message});
    let Ok(entry) = aigit.request(&req) else {
        return Landing::Nothing;
    };
    let Some(id) = entry["entry"].as_i64() else {
        return Landing::Nothing;
    };
    state.requests.retain(|r| r.entry != id);
    state.requests.push(Request {
        entry: id,
        version: version.to_string(),
        signal: signal.to_string(),
        at: now(),
    });
    if matches!(signal, "commit" | "check") {
        state.say(&format!("land:{id}"), false, words::landing(signal));
    }
    state.idle_steps = 0;
    Landing::Asked(id)
}

/// The version holds exactly what main holds: nothing to land.
fn same_as_main(place: &Place, look: &Look, version: &str) -> bool {
    let main = look.main.as_deref().unwrap_or("refs/aigit/main");
    let trees = git(
        &place.root,
        &[
            "rev-parse",
            &format!("{version}^{{tree}}"),
            &format!("{main}^{{tree}}"),
        ],
    );
    match trees {
        Ok(out) => {
            let trees: Vec<&str> = out.lines().collect();
            trees.len() == 2 && trees[0] == trees[1]
        }
        Err(_) => false,
    }
}

/// A landing's state is final.
pub fn is_final(state: &str) -> bool {
    matches!(state, "landed" | "rejected" | "noop" | "canceled")
}

/// Wait up to `limit` for a landing to finish. Its final state and reason,
/// or `None` if it did not finish in time.
pub fn wait(aigit: &Aigit, entry: i64, limit: Duration) -> Option<(String, String)> {
    let until = Instant::now() + limit;
    loop {
        if let Ok(e) = aigit.request(&json!({"op": "entry", "entry": entry})) {
            let state = e["state"].as_str().unwrap_or("");
            if is_final(state) {
                return Some((state.to_string(), why(&e)));
            }
        }
        if Instant::now() >= until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Why a landing request ended as it did: the words of whoever refused
/// it (and who that was), else aigit's reason code.
fn why(entry: &serde_json::Value) -> String {
    let detail = &entry["detail"];
    let message = detail["message"].as_str().unwrap_or("").trim();
    let reason = entry["reason"].as_str().unwrap_or("");
    match (detail["by"].as_str(), message.is_empty()) {
        (_, true) => reason.to_string(),
        (Some(by), false) => format!("{by}：{message}"),
        (None, false) => message.to_string(),
    }
}

/// Turn finished landings into things to say: landed (a note, except at
/// the end of a turn, where nobody would read it), not landed (an
/// interrupt, with the reason as quoted material).
pub fn results(state: &mut DirState, aigit: &Aigit, look: Option<&Look>) {
    let requests = std::mem::take(&mut state.requests);
    for request in requests {
        let known = look
            .and_then(|l| l.queue.as_ref())
            .filter(|(entry, _, _)| *entry == request.entry)
            .map(|(_, st, _)| (st.clone(), String::new()));
        let (st, mut reason) = match known {
            Some(found) if !matches!(found.0.as_str(), "rejected" | "canceled") => found,
            _ => match aigit.request(&json!({"op": "entry", "entry": request.entry})) {
                Ok(e) => (e["state"].as_str().unwrap_or("").to_string(), why(&e)),
                Err(e) if e.starts_with("not_found") => ("canceled".into(), String::new()),
                Err(_) => (String::new(), String::new()),
            },
        };
        let key = format!("land:{}", request.entry);
        match st.as_str() {
            "landed" if request.signal == "turn_end" => state.unsay(&key),
            "landed" => state.say(&key, false, words::landed(&request.signal)),
            "noop" => state.unsay(&key),
            "rejected" | "canceled" => {
                state.unsay(&key);
                if reason.is_empty() {
                    reason = st.clone();
                }
                let text = format!(
                    "{}\n{}",
                    words::not_landed(&request.signal),
                    words::quoted(&reason)
                );
                state.say("land-failed", true, text);
            }
            _ => state.requests.push(request),
        }
    }
}
