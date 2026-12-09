//! Interactions with `aigit` CLI (`aigit agent tell`).

use crate::engine::UnitSummary;
use crate::git::{Repo, short_id};
use crate::state::BlockRecord;
use aigit_plugin_kit::aigit::{
    self, MailExpect, TellAction, TellOutcome, TellReport, TellReq, TellTarget,
};
use aigit_plugin_kit::notes;

pub use aigit::MailState;

/// Identity of a remote `aigit-upstream` mailbox letter (`id` + persistent `mail_box` UUID).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailRef {
    pub id: i64,
    pub box_id: Option<String>,
}

pub const TELL_KEY: &str = "aigit-test";
pub const GONE_TELL_PREFIX: &str = "aigit-test-gone";
const MAX_LISTED_TESTS: usize = 20;

/// Format a bullet list of test names capped at `MAX_LISTED_TESTS`.
fn format_test_list(tests: &[String]) -> String {
    let mut out = String::new();
    for name in tests.iter().take(MAX_LISTED_TESTS) {
        out.push_str(&format!("\n- {name}"));
    }
    if tests.len() > MAX_LISTED_TESTS {
        out.push_str(&format!("\n- ... 等共 {} 个测试", tests.len()));
    }
    out
}

/// Format the failure message for one broken block.
pub fn format_failure_text(
    block_name: &str,
    culprit_commit: &str,
    timed_out: bool,
    timeout_secs: u64,
    failed_tests: &[String],
    output_tail: &str,
) -> String {
    let short = short_id(culprit_commit);
    let how = if timed_out {
        format!("超时了（超过 {timeout_secs} 秒）")
    } else {
        "失败了".to_string()
    };
    let mut text = format!("aigit-test：这次落地（{short}）让 {block_name} 的测试{how}，请修。");
    if !failed_tests.is_empty() {
        text.push_str("\n失败的测试：");
        text.push_str(&format_test_list(failed_tests));
    }
    let tail = output_tail.trim();
    if !tail.is_empty() {
        text.push_str("\n\n失败输出：\n");
        text.push_str(tail);
    }
    text
}

/// Format the non-todo note sent to the author when previously passing tests
/// disappeared or became skipped.
pub fn format_gone_text(
    block_name: &str,
    culprit_commit: &str,
    gone: &[String],
    skipped: &[String],
    added: &[String],
) -> String {
    let short = short_id(culprit_commit);
    let what = match (gone.is_empty(), skipped.is_empty()) {
        (false, true) => "不见了",
        (true, false) => "被跳过了",
        _ => "不见了或被跳过",
    };
    let mut text = format!(
        "aigit-test：这次落地（{short}）之后，块 {block_name} 里原本通过的测试{what}（是有意删的就不用管，不是就补回来）："
    );
    if !gone.is_empty() {
        text.push_str("\n不再存在：");
        text.push_str(&format_test_list(gone));
    }
    if !skipped.is_empty() {
        text.push_str("\n被跳过：");
        text.push_str(&format_test_list(skipped));
    }
    if !added.is_empty() {
        text.push_str("\n同时新增的测试（若是改名可对照）：");
        text.push_str(&format_test_list(added));
    }
    text
}

/// Format the summary text stored in `tests_gone` alarms for `aigit test status`.
pub fn format_gone_alarm_text(
    block_name: &str,
    culprit_commit: &str,
    gone: &[String],
    skipped: &[String],
    added: &[String],
) -> String {
    let short = short_id(culprit_commit);
    let mut parts = Vec::new();
    if !gone.is_empty() {
        parts.push(format!("不见了 {} 个：{}", gone.len(), preview_names(gone)));
    }
    if !skipped.is_empty() {
        parts.push(format!(
            "被跳过 {} 个：{}",
            skipped.len(),
            preview_names(skipped)
        ));
    }
    if !added.is_empty() {
        parts.push(format!(
            "同时新增 {} 个：{}",
            added.len(),
            preview_names(added)
        ));
    }
    format!(
        "块 {block_name} 原本通过的测试{}（源自 {short}）",
        parts.join("；")
    )
}

fn preview_names(tests: &[String]) -> String {
    const LIMIT: usize = 5;
    let shown: Vec<&str> = tests.iter().take(LIMIT).map(String::as_str).collect();
    if tests.len() > LIMIT {
        format!("{} 等 {} 个", shown.join(", "), tests.len())
    } else {
        shown.join(", ")
    }
}

/// Who is told: a directory on this machine, or one on another machine,
/// reached through the multi-machine mailbox (`aigit upstream at <change>`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Target {
    /// What the words are kept under (`told_dir`): the directory, or
    /// `<machine>:<path>` for one on another machine.
    pub dir: String,
    /// The change to send through (`told_change`); `None`: told here.
    pub via: Option<String>,
}

impl Target {
    pub fn here(dir: &str) -> Self {
        let (dir, via) = (dir.to_string(), None);
        Self { dir, via }
    }

    pub fn far(machine: &str, path: &str, change: &str) -> Self {
        let dir = format!("{machine}:{path}");
        Self {
            dir,
            via: Some(change.to_string()),
        }
    }

    fn as_tell_target(&self) -> TellTarget<'_> {
        match &self.via {
            Some(change) => TellTarget::RemoteChange(change),
            None => TellTarget::LocalDir(&self.dir),
        }
    }
}

/// Who to tell about what `change` did: its directory here, or on
/// another machine through the mailbox. `Err`: `dir_gone` or `dir_unknown`.
pub fn target_of(repo: &Repo, change: &str) -> Result<Target, &'static str> {
    match aigit::change_place(&repo.common_dir, change)? {
        aigit::Place::Here(dir) => Ok(Target::here(&dir)),
        aigit::Place::Remote { machine, path } => Ok(Target::far(&machine, &path, change)),
    }
}

fn dispatch(repo: &Repo, target: &Target, key: &str, action: TellAction<'_>) -> TellReport {
    aigit::send_tell(
        &repo.common_dir,
        &TellReq {
            target: target.as_tell_target(),
            key,
            action,
            allow_remote: true,
        },
    )
}

/// Attempt to tell the agent in `target` about the failure via `aigit agent
/// tell`. `main`: the main commit the failure was seen on; the words hold
/// only while main is there (`--main`, see `docs/plus/agent/`).
/// Returns `Ok(Some(mail_ref))` when queued into `aigit-upstream`'s mailbox,
/// `Ok(None)` when delivered locally, or `Err(reason)` to hold in `status`.
pub fn send_tell(
    repo: &Repo,
    target: &Target,
    text: &str,
    paths: &[String],
    main: &str,
) -> Result<Option<MailRef>, &'static str> {
    let report = dispatch(
        repo,
        target,
        TELL_KEY,
        TellAction::Say {
            text,
            todo: true,
            paths,
            version: None,
            main: Some(main),
        },
    );
    match report.outcome.held_reason() {
        None => Ok(report.outcome.mail_ref().map(|(id, box_id)| MailRef {
            id,
            box_id: box_id.map(str::to_string),
        })),
        Some(why) => Err(why),
    }
}

/// Key under which `tests_gone` non-todo notes are stored for `block_name`.
pub fn gone_key(block_name: &str) -> String {
    format!("{GONE_TELL_PREFIX}:{block_name}")
}

/// Send a non-todo note (`aigit agent tell` without `--todo`) to `target` when
/// previously passing tests disappeared or were skipped.
///
/// `aigit-agent tell` rejects non-todo notes without at least one path
/// (`no_paths`); refuse upfront rather than sending an invalid empty-path call.
pub fn send_gone_note(
    repo: &Repo,
    target: &Target,
    block_name: &str,
    text: &str,
    paths: &[String],
) -> Result<(), &'static str> {
    send_gone_note_key(repo, target, &gone_key(block_name), text, paths)
}

/// Send a non-todo `tests_gone` note under an explicit `key`.
pub fn send_gone_note_key(
    repo: &Repo,
    target: &Target,
    key: &str,
    text: &str,
    paths: &[String],
) -> Result<(), &'static str> {
    let report = dispatch(
        repo,
        target,
        key,
        TellAction::Say {
            text,
            todo: false,
            paths,
            version: None,
            main: None,
        },
    );
    match report.outcome.held_reason() {
        None => Ok(()),
        Some(why) => Err(why),
    }
}

/// Clear any previously delivered `aigit-agent` message under `key` on `target`.
pub fn clear_key(repo: &Repo, target: &Target, key: &str) {
    let _ = dispatch(repo, target, key, TellAction::Clear);
}

/// Clear a previously delivered `aigit-test` message on `target`.
pub fn clear_tell(repo: &Repo, target: &Target) {
    clear_key(repo, target, TELL_KEY);
}

/// Clear a previously delivered `aigit-test` message on `target`, or replace it with
/// remaining failures (seen on `main`) if other blocks blamed on it are still failing.
pub fn clear_or_update_tell(
    repo: &Repo,
    target: &Target,
    remaining_texts: &[String],
    remaining_paths: &[String],
    main: &str,
) {
    if remaining_texts.is_empty() {
        clear_tell(repo, target);
    } else {
        let joined = remaining_texts.join("\n\n---\n\n");
        let _ = send_tell(repo, target, &joined, remaining_paths, main);
    }
}

/// Main moved on and is being tested: what was told to `target` may no longer
/// hold, so the agent waits for the result (`tell --checking`).
pub fn mark_checking(repo: &Repo, target: &Target) {
    let _ = dispatch(repo, target, TELL_KEY, TellAction::Checking);
}

/// Outcome of confirming previously delivered failure words for `main`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmOutcome {
    /// Confirmed (`Some(mail_ref)` when a new remote mailbox letter was queued).
    Confirmed(Option<MailRef>),
    /// Could not confirm (lost locally, or previous remote letter did not finish `done`).
    NeedsResend,
    /// Remote machine reported the target directory no longer exists (`dir_gone`).
    DirGone,
}

/// Query `aigit upstream mail show <mail_id> --json` to verify the terminal state
/// and identity (`mail_box`/`change`/`dir`) of mailbox letter `mail` without
/// confusing dismissed failures, unconfirmed `--main` replies, or rebuilt-mailbox
/// ID collisions with `done`/`dir_gone` (S18/S19).
pub fn check_mail(repo: &Repo, target: &Target, mail: &MailRef) -> MailState {
    let dir = crate::deliver::display_dir(target);
    aigit::upstream_mail_state_checked(
        &repo.common_dir,
        mail.id,
        MailExpect {
            mail_box: mail.box_id.as_deref(),
            change: target.via.as_deref(),
            dir: (!dir.is_empty()).then_some(dir.as_str()),
        },
    )
}

/// Clear a pending `--checking` state without asserting that an untested main
/// commit still fails (fallback when `confirm_tell` on the prior main fails,
/// e.g. after history rewrite). Returns the queued mailbox reference if remote.
pub fn release_checking(
    repo: &Repo,
    target: &Target,
    texts: &[String],
    paths: &[String],
) -> Option<MailRef> {
    if texts.is_empty() {
        let _ = dispatch(repo, target, TELL_KEY, TellAction::Clear);
        None
    } else {
        let joined = texts.join("\n\n---\n\n");
        let report = dispatch(
            repo,
            target,
            TELL_KEY,
            TellAction::Say {
                text: &joined,
                todo: true,
                paths,
                version: None,
                main: None,
            },
        );
        report.outcome.mail_ref().map(|(id, box_id)| MailRef {
            id,
            box_id: box_id.map(str::to_string),
        })
    }
}

/// The failures told to `target` still hold on `main` (`tell --main` with no
/// text: the words stay as they were).
///
/// For remote mailbox targets (`target.via.is_some()`), first verifies via
/// `aigit upstream mail show <id> --json` that `prev_mail` belongs to the same
/// `mail_box`/`change`/`dir` and actually finished (`done`, and if it was itself
/// a confirm-only call, returned `confirmed: true`); otherwise returns `NeedsResend`
/// so the caller resends the full `--todo`.
pub fn confirm_tell(
    repo: &Repo,
    target: &Target,
    main: &str,
    prev_mail: Option<&MailRef>,
) -> ConfirmOutcome {
    if target.via.is_some() {
        let Some(mail) = prev_mail else {
            return ConfirmOutcome::NeedsResend;
        };
        match check_mail(repo, target, mail) {
            MailState::Done => {}
            MailState::DirGone => return ConfirmOutcome::DirGone,
            MailState::NotDone => return ConfirmOutcome::NeedsResend,
        }
    }
    let report = dispatch(
        repo,
        target,
        TELL_KEY,
        TellAction::Confirm {
            version: None,
            main: Some(main),
        },
    );
    match report.outcome {
        TellOutcome::Queued {
            mail_id, mail_box, ..
        } => ConfirmOutcome::Confirmed(Some(MailRef {
            id: mail_id,
            box_id: mail_box,
        })),
        TellOutcome::Delivered { confirmed: true } => ConfirmOutcome::Confirmed(None),
        _ => ConfirmOutcome::NeedsResend,
    }
}

/// How a failing or flaky block reads in a note or `status`:
/// `<block>：失败（超时），源自 <commit>`.
pub fn describe_problem(
    block: &str,
    state: &str,
    timed_out: bool,
    culprit: Option<&str>,
) -> String {
    if state == "flaky" {
        return format!("{block}：时好时坏（不怪任何落地）");
    }
    let mut s = format!("{block}：失败");
    if timed_out {
        s.push_str("（超时）");
    }
    if let Some(c) = culprit {
        s.push_str(&format!("，源自 {}", short_id(c)));
    }
    s
}

/// Whether the existing commit note's latest `tests` paragraph already says the same as `new`.
pub fn same_result(existing_note: Option<&str>, new: &str) -> bool {
    notes::same_tests_result(existing_note, new)
}

pub fn build_note(summaries: &[UnitSummary], problems: &[&BlockRecord]) -> String {
    if problems.is_empty() {
        let ran: Vec<&str> = summaries
            .iter()
            .filter(|s| s.block != "all")
            .map(|s| s.block.as_str())
            .collect();
        return notes::format_tests_pass(&ran);
    }
    let mut details = Vec::new();
    let mut culprits = Vec::new();
    for b in problems {
        let culprit = b.culprit_commit.as_deref();
        let line = describe_problem(&b.display_name, &b.state, b.timed_out, culprit);
        let alarm = if b.alarm_text.is_some() {
            " [警报]"
        } else {
            ""
        };
        details.push(format!("{line}{alarm}"));
        if b.state != "flaky"
            && let Some(c) = culprit
        {
            culprits.push(c);
        }
    }
    notes::format_tests_fail(&details, &culprits)
}
