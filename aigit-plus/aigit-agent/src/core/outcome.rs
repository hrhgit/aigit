//! Unified landing-outcome state transitions shared by `timing`, `deliver`,
//! `turn`, and `events` (`on-event`): reconciling finished queue entries
//! (`landed`, `noop`, `rejected`, `canceled`), classifying actionable code
//! rejections vs environment / hook-infrastructure faults, and managing
//! `land-failed` / `land-env` / `queue-alarm:*` words and alarms.

use super::run::now;
use super::state::{DirState, RejectedLanding, Request};
use super::word::{CORE, Word};
use super::words;
use serde_json::Value;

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

/// Whether a queue entry has reached a terminal state.
pub fn entry_done(entry: &Value) -> bool {
    matches!(
        entry["state"].as_str(),
        Some("landed" | "rejected" | "noop" | "canceled")
    )
}

/// Structured detail attached to a `rejected` or `canceled` queue entry/event.
#[derive(Clone, Copy, Debug, Default)]
pub struct FailureDetail<'a> {
    pub reason_code: &'a str,
    pub why_text: &'a str,
    pub main_commit: Option<&'a str>,
    /// Specific files blamed by a `pre-land` hook (`detail.paths`); empty means
    /// hang the failure word on all files in the landing request.
    pub paths: &'a [String],
    /// `detail.infra == true` emitted by the kernel for hook infrastructure faults.
    pub infra: bool,
}

/// Terminal outcome of a single queue entry, unified across `aigit request`
/// polling (`results_with_mode`), `aigit status` recovery (`reconcile_queue_from_look`),
/// and `on-event` (`events.rs`).
pub enum EntryOutcome<'a> {
    Landed {
        version: Option<&'a str>,
    },
    Noop {
        version: Option<&'a str>,
    },
    Rejected {
        version: Option<&'a str>,
        detail: FailureDetail<'a>,
    },
    Canceled {
        version: Option<&'a str>,
        detail: FailureDetail<'a>,
    },
}

/// Summary returned by [`apply_entry_outcome`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OutcomeApplied {
    pub handled: bool,
    pub env_fault: bool,
}

/// Apply one terminal queue outcome to `state`.
///
/// Shared by `events.rs`, `results_with_mode`, and `reconcile_queue_from_look`
/// so `handled_entry`, `requests`, `batch` recovery, `landed_version`, alarms,
/// and `land-failed` / `land-env` / `queue-alarm:*` words always transition in
/// lockstep.
pub fn apply_entry_outcome(
    state: &mut DirState,
    entry: Option<i64>,
    outcome: EntryOutcome<'_>,
    fallback_files: impl FnOnce(&str) -> Vec<String>,
    from_turn_end: bool,
) -> OutcomeApplied {
    let outcome_ver = match &outcome {
        EntryOutcome::Landed { version }
        | EntryOutcome::Noop { version }
        | EntryOutcome::Rejected { version, .. }
        | EntryOutcome::Canceled { version, .. } => version.filter(|s| !s.is_empty()),
    };
    let req_pos = entry
        .and_then(|id| state.landing.requests.iter().position(|r| r.entry == id))
        .or_else(|| {
            if matches!(
                outcome,
                EntryOutcome::Landed { .. } | EntryOutcome::Noop { .. }
            ) {
                outcome_ver.and_then(|v| state.landing.requests.iter().position(|r| r.version == v))
            } else {
                None
            }
        });

    if let Some(id) = entry {
        if req_pos.is_none() && id <= state.landing.handled_entry {
            return OutcomeApplied::default();
        }
        state.landing.handled_entry = state.landing.handled_entry.max(id);
        state.withdraw(CORE, &queue_alarm_key(id));
    }

    match outcome {
        EntryOutcome::Landed { .. } => {
            apply_settled_outcome(state, req_pos, entry, outcome_ver, true)
        }
        EntryOutcome::Noop { .. } => {
            apply_settled_outcome(state, req_pos, entry, outcome_ver, false)
        }
        EntryOutcome::Rejected { detail, .. } => apply_failed_outcome(
            state,
            req_pos,
            entry,
            outcome_ver,
            "rejected",
            detail,
            fallback_files,
            from_turn_end,
        ),
        EntryOutcome::Canceled { detail, .. } => apply_failed_outcome(
            state,
            req_pos,
            entry,
            outcome_ver,
            "canceled",
            detail,
            fallback_files,
            from_turn_end,
        ),
    }
}

fn apply_settled_outcome(
    state: &mut DirState,
    req_pos: Option<usize>,
    entry: Option<i64>,
    outcome_ver: Option<&str>,
    is_landed: bool,
) -> OutcomeApplied {
    let req = req_pos.map(|pos| state.landing.requests.remove(pos));
    if let Some(r) = &req {
        state.landing.handled_entry = state.landing.handled_entry.max(r.entry);
        state.withdraw(CORE, &queue_alarm_key(r.entry));
    }
    let ver = outcome_ver
        .map(str::to_string)
        .or_else(|| req.as_ref().map(|r| r.version.clone()));
    if is_landed {
        let mut cleared_ids = Vec::new();
        state.landing.requests.retain(|r| {
            let stale =
                entry.is_some_and(|id| r.entry <= id) || ver.as_deref() == Some(r.version.as_str());
            if stale {
                cleared_ids.push(r.entry);
                false
            } else {
                true
            }
        });
        for id in cleared_ids {
            state.landing.handled_entry = state.landing.handled_entry.max(id);
            state.withdraw(CORE, &queue_alarm_key(id));
        }
    }
    if let Some(ver) = ver {
        if state.repo.version.as_deref() == Some(ver.as_str()) {
            state.landing.clear_batch();
            state.landing.idle_steps = 0;
        }
        if state.landing.checked_version.as_deref() == Some(ver.as_str()) {
            state.landing.checked_version = None;
        }
        state.landing.landed_version = Some(ver);
    }
    if let Some(head) = req
        .as_ref()
        .and_then(|r| r.head.clone())
        .or_else(|| state.repo.head.clone())
    {
        state.landing.landed_head = Some(head);
    }
    // Both `landed` and `noop` prove the work is already on main: clear any
    // stale rejection todo/alarm from an earlier version (#112).
    clear_landing_failures(state);
    if is_landed && state.landing.requests.is_empty() {
        withdraw_queue_alarms(state);
    }
    OutcomeApplied {
        handled: true,
        env_fault: false,
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_failed_outcome(
    state: &mut DirState,
    req_pos: Option<usize>,
    entry: Option<i64>,
    outcome_ver: Option<&str>,
    state_name: &str,
    detail: FailureDetail<'_>,
    fallback_files: impl FnOnce(&str) -> Vec<String>,
    from_turn_end: bool,
) -> OutcomeApplied {
    let was_tracked = req_pos.is_some();
    let req = take_or_recover_request(state, req_pos, entry, outcome_ver, fallback_files);
    if state_name == "canceled"
        && (matches!(detail.reason_code, "replaced" | "closed") || !was_tracked)
    {
        return OutcomeApplied {
            handled: true,
            env_fault: false,
        };
    }
    restore_batch_on_failure(state, &req);
    let env_fault = handle_terminal_failure(state, &req, state_name, detail, from_turn_end);
    OutcomeApplied {
        handled: true,
        env_fault,
    }
}

fn take_or_recover_request(
    state: &mut DirState,
    req_pos: Option<usize>,
    entry: Option<i64>,
    version: Option<&str>,
    fallback_files: impl FnOnce(&str) -> Vec<String>,
) -> Request {
    match req_pos {
        Some(pos) => state.landing.requests.remove(pos),
        None => {
            let ver = version.unwrap_or("").to_string();
            let files = if !state.landing.batch.is_empty() {
                state.landing.batch.clone()
            } else {
                fallback_files(&ver)
            };
            Request {
                entry: entry.unwrap_or(0),
                version: ver,
                signal: String::new(),
                at: now(),
                files,
                head: None,
            }
        }
    }
}

/// Restore the rejected/canceled request's files back into `landing.batch` while
/// the change is still open and that version has not landed, so later signals
/// (Signal 4 / Signal 5) can re-attempt landing once main advances or files change.
fn restore_batch_on_failure(state: &mut DirState, req: &Request) {
    if state.repo.change.is_none() {
        return;
    }
    if !req.version.is_empty()
        && state.landing.landed_version.as_deref() == Some(req.version.as_str())
    {
        return;
    }
    for f in &req.files {
        if !state.landing.batch.contains(f) {
            state.landing.batch.push(f.clone());
        }
    }
}

/// Why a landing request ended as it did: the words of whoever refused
/// it (and who that was), else aigit's reason code. Avoids repeating `by：`
/// when the kernel already prefixed `aigit-{by}：` or `{by}：`.
pub fn why(entry: &Value) -> String {
    let detail = &entry["detail"];
    let message = detail["message"].as_str().unwrap_or("").trim();
    let reason = entry["reason"].as_str().unwrap_or("");
    let by = detail["by"].as_str().filter(|s| !s.is_empty());
    match (by, message.is_empty()) {
        (Some(by), true) if !reason.is_empty() => format!("{by}：{reason}"),
        (Some(by), true) => by.to_string(),
        (None, true) => reason.to_string(),
        (Some(by), false) => {
            let already_named = message == format!("aigit-{by}")
                || message.starts_with(&format!("aigit-{by}："))
                || message.starts_with(&format!("{by}："));
            if already_named {
                message.to_string()
            } else {
                format!("{by}：{message}")
            }
        }
        (None, false) => message.to_string(),
    }
}

/// Build the `land-failed` todo for a request that ended as `rejected` or
/// `canceled`, attaching it to `files` (either `detail.paths` or `request.files`).
pub fn fail_word(request: &Request, files: &[String], state_name: &str, reason: &str) -> Word {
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
    Word::new(CORE, LAND_FAILED, true, files.to_vec(), text)
}

/// Whether a rejected landing was caused by an environment / infrastructure /
/// hook-execution fault that the agent cannot fix by editing repository code.
pub fn is_env_fault(reason_code: &str, message: &str) -> bool {
    if matches!(reason_code, "error" | "missing") {
        return true;
    }
    if reason_code != "hook" {
        return false;
    }
    let body = strip_program_prefixes(message);
    const HOOK_INFRA_PREFIXES: &[&str] = &[
        "hook 无法启动：",
        "hooks/pre-land 不见了",
        "没有找到程序 ",
        "登记时记下的程序 ",
        "读不出配置 ",
        "配置 aigit.preLand 里的名字 ",
        "hook 超时",
        "hook 的输出超过 ",
        "hook 的回答里 decision 是 ",
        "hook 的回答里 paths 是 ",
    ];
    HOOK_INFRA_PREFIXES.iter().any(|p| body.starts_with(p))
}

fn strip_program_prefixes(mut msg: &str) -> &str {
    loop {
        let trimmed = msg.trim_start();
        let Some((prefix, rest)) = trimmed.split_once('：') else {
            return trimmed;
        };
        let rest = rest.trim_start();
        let is_program = prefix.starts_with("aigit-") || prefix.starts_with("hooks/");
        let is_dup_by = !prefix.is_empty()
            && (rest.starts_with(&format!("aigit-{prefix}："))
                || rest.starts_with(&format!("{prefix}：")));
        if is_program || is_dup_by {
            msg = rest;
        } else {
            return trimmed;
        }
    }
}

/// Handle a terminal rejected/canceled landing uniformly for both `results`
/// and `on-event`. Returns `true` if classified as an environment fault.
pub fn handle_terminal_failure(
    state: &mut DirState,
    request: &Request,
    state_name: &str,
    detail: FailureDetail<'_>,
    from_turn_end: bool,
) -> bool {
    if state_name == "canceled" && detail.reason_code == "replaced" {
        return false;
    }
    let shown = if detail.why_text.is_empty() {
        if detail.reason_code.is_empty() {
            state_name
        } else {
            detail.reason_code
        }
    } else {
        detail.why_text
    };
    let env_fault = state_name == "rejected"
        && (detail.infra || is_env_fault(detail.reason_code, detail.why_text));
    if state_name == "rejected" {
        let main = detail
            .main_commit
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
    let word_files = if !detail.paths.is_empty() {
        detail.paths
    } else {
        &request.files
    };
    if env_fault {
        state.raise("land_env", words::alarm_land_env(shown));
        state.withdraw(CORE, LAND_FAILED);
        if from_turn_end {
            eprintln!("aigit-agent: 落地因环境故障被退回（{shown}），已记入警报，先放行回合结束");
        } else if !word_files.is_empty() {
            let note = Word::new(
                CORE,
                LAND_ENV,
                false,
                word_files.to_vec(),
                words::land_env_note(shown),
            );
            state.put(note, false);
        }
    } else {
        state.clear_alarm("land_env");
        state.withdraw(CORE, LAND_ENV);
        state.put(fail_word(request, word_files, state_name, shown), false);
    }
    env_fault
}

/// Clear rejection tracking and environment-fault alarm once a landing succeeds.
pub fn clear_landing_failures(state: &mut DirState) {
    state.landing.last_rejected = None;
    state.clear_alarm("land_env");
    state.withdraw(CORE, LAND_FAILED);
    state.withdraw(CORE, LAND_ENV);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn why_does_not_repeat_aigit_plugin_prefix() {
        let entry = json!({
            "reason": "hook",
            "detail": {
                "by": "ghost",
                "message": "aigit-ghost：没有找到程序 aigit-ghost（配置 aigit.preLand 里登记了 ghost）"
            }
        });
        assert_eq!(
            why(&entry),
            "aigit-ghost：没有找到程序 aigit-ghost（配置 aigit.preLand 里登记了 ghost）"
        );
        let plain = json!({
            "reason": "hook",
            "detail": {"by": "lint", "message": "unused import"}
        });
        assert_eq!(why(&plain), "lint：unused import");
    }

    #[test]
    fn is_env_fault_covers_plugin_infra_and_excludes_main_moved() {
        assert!(is_env_fault(
            "hook",
            "aigit-ghost：没有找到程序 aigit-ghost（配置 aigit.preLand 里登记了 ghost）"
        ));
        assert!(is_env_fault(
            "hook",
            "ghost：aigit-ghost：登记时记下的程序 /x/aigit-ghost 不在了"
        ));
        assert!(is_env_fault(
            "hook",
            "aigit-test：读不出配置 aigit.program.test：boom"
        ));
        assert!(is_env_fault("hook", "aigit-test：hook 超时"));
        assert!(is_env_fault(
            "hook",
            "aigit-test：hook 的回答里 paths 是 123，要是文件名的列表，按不放行"
        ));
        assert!(is_env_fault("error", "git failed"));
        assert!(is_env_fault("missing", "commit gone"));
        // L-08(b): main_moved is a retriable race, not an environment fault.
        assert!(!is_env_fault("main_moved", "main moved"));
        // Actionable code rejection must remain actionable.
        assert!(!is_env_fault("hook", "aigit-fmt：src/lib.rs 需要格式化"));
    }

    #[test]
    fn detail_infra_classifies_env_fault_regardless_of_message_wording() {
        let mut st = DirState::fresh("/tmp/demo");
        let req = Request {
            entry: 1,
            version: "v1".into(),
            signal: "turn_end".into(),
            at: 10,
            files: vec!["a.rs".into(), "b.rs".into()],
            head: None,
        };
        let env = handle_terminal_failure(
            &mut st,
            &req,
            "rejected",
            FailureDetail {
                reason_code: "hook",
                why_text: "custom plugin infra crash",
                main_commit: Some("m1"),
                paths: &["b.rs".into()],
                infra: true,
            },
            false,
        );
        assert!(env);
        assert!(st.alarm_text("land_env").is_some());
        assert_eq!(st.word(CORE, LAND_ENV).unwrap().paths, vec!["b.rs"]);
    }
}
