use super::*;
use crate::contract::{HostCapabilities, Moment, Output};
use crate::core::note::{CORE, MAIN, PerFile};
use serde_json::{Value, json};

struct StubHost {
    can_carry: bool,
}

impl Host for StubHost {
    fn name(&self) -> &'static str {
        "stub"
    }

    fn parse_fields(
        &self,
        _hook: Option<&str>,
        _payload: &Value,
    ) -> Result<Option<HookEvent>, String> {
        Ok(None)
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            before_model: true,
            context_session_start: self.can_carry,
            context_turn_start: self.can_carry,
            context_before_model: self.can_carry,
            context_before_tool: self.can_carry,
            context_after_tool: self.can_carry,
            context_task_update: self.can_carry,
        }
    }

    fn body(&self, _event: &HookEvent, _reply: &Reply) -> Option<Value> {
        None
    }

    fn render_hook(
        &self,
        _event: Option<&HookEvent>,
        _hook: Option<&str>,
        _reply: &Reply,
    ) -> Output {
        Output::quiet()
    }
}

fn event() -> HookEvent {
    HookEvent {
        host: "stub".into(),
        moment: Moment::AfterTool,
        hook_name: "PostToolUse".into(),
        session: Some("s1".into()),
        subagent: None,
        cwd: None,
        tool: None,
        turn_end: None,
        raw: json!({}),
    }
}

fn text(reply: Reply) -> String {
    match reply {
        Reply::Context { text } => text,
        Reply::Nothing => String::new(),
        Reply::Deny { reason } | Reply::Continue { reason } => reason,
    }
}

#[test]
fn per_file_note_names_only_touched_and_due_files() {
    let mut s = DirState::fresh("/w");
    let paths = vec!["a.rs".into(), "b.rs".into(), "c.rs".into()];
    let template = "{files} 变了";
    let mut w = Note::new(
        CORE,
        "k",
        false,
        paths.clone(),
        super::super::texts::fill_at(template, &paths, &Default::default()),
    );
    w.per_file = Some(PerFile {
        template: template.into(),
        spots: Default::default(),
        hunks: Default::default(),
    });
    s.put(w, false);

    // First call cannot carry: queues a.rs as due.
    let silent = StubHost { can_carry: false };
    assert_eq!(
        say(
            &mut s,
            &silent,
            &event(),
            MAIN,
            &["a.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );

    // Next call can carry and also touches c.rs: says a.rs and c.rs, not b.rs.
    let loud = StubHost { can_carry: true };
    let got = text(say(
        &mut s,
        &loud,
        &event(),
        MAIN,
        &["c.rs".into()],
        Wait::default,
    ));
    assert_eq!(got, "（aigit 附注）`a.rs`、`c.rs` 变了");

    // Remaining file b.rs is still undelivered and named alone when touched.
    let got = text(say(
        &mut s,
        &loud,
        &event(),
        MAIN,
        &["b.rs".into()],
        Wait::default,
    ));
    assert_eq!(got, "（aigit 附注）`b.rs` 变了");
    assert!(s.note(CORE, "k").is_none());
}

#[test]
fn note_with_read_clears_is_cleared_silently_on_read_and_warns_only_on_edit() {
    let mut s = DirState::fresh("/w");
    let paths = vec!["a.rs".into(), "b.rs".into()];
    let mut w = Note::new(
        CORE,
        "caught-up",
        false,
        paths.clone(),
        texts::caught_up(&paths, &Default::default()),
    );
    w.read_clears = true;
    w.per_file = Some(PerFile {
        template: texts::CAUGHT_UP_TEMPLATE.into(),
        spots: Default::default(),
        hunks: Default::default(),
    });
    s.put(w, false);
    let other = Note::new(CORE, "o", false, vec!["a.rs".into()], "别的".into());
    s.put(other, false);

    let loud = StubHost { can_carry: true };
    let read_a = ["a.rs".to_string()];
    // Reading a.rs silently clears a.rs from caught-up without saying anything.
    assert_eq!(
        say_read(
            &mut s,
            &loud,
            &event(),
            MAIN,
            &[],
            &read_a,
            &[],
            Wait::default
        ),
        Reply::Nothing
    );
    // Editing a.rs afterwards says only the unrelated note, not caught-up.
    let got = text(say(&mut s, &loud, &event(), MAIN, &read_a, Wait::default));
    assert_eq!(got, "（aigit 附注）别的");
    // Editing b.rs (never re-read) warns with CAUGHT_UP_TEMPLATE and finishes the note.
    let got = text(say(
        &mut s,
        &loud,
        &event(),
        MAIN,
        &["b.rs".into()],
        Wait::default,
    ));
    assert!(
        got.contains("`b.rs` 刚被主干的新内容改过，请重新读一下，再核对你这次的修改。"),
        "{got}"
    );
    assert!(s.note(CORE, "caught-up").is_none());
}

#[test]
fn directory_prefix_note_matches_files_under_directory_not_siblings() {
    let mut s = DirState::fresh("/w");
    let w = Note::new(
        TELL,
        "tests",
        false,
        vec!["a".into()],
        "aigit-test：a 目录下有回归".into(),
    );
    s.put(w, false);

    let loud = StubHost { can_carry: true };
    // Sibling prefix `ab/x.rs` must NOT match `a`.
    assert_eq!(
        say(
            &mut s,
            &loud,
            &event(),
            MAIN,
            &["ab/x.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );
    // File inside `a/` matches and marks `"a"` told.
    let got = text(say(
        &mut s,
        &loud,
        &event(),
        MAIN,
        &["a/sub/x.rs".into()],
        Wait::default,
    ));
    assert_eq!(got, "（aigit 转交）aigit-test：a 目录下有回归");
    // Told once: another file under `a/` does not repeat it.
    assert_eq!(
        say(
            &mut s,
            &loud,
            &event(),
            MAIN,
            &["a/other.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );
}

#[test]
fn maybe_stale_distinguishes_files_main_and_both_premises() {
    let mut s = DirState::fresh("/w");
    s.repo.version_tree = Some("t1".into());
    s.repo.main = Some("m1".into());
    let mut w = Note::new(TELL, "k", true, vec![], "请修".into());
    {
        let p = w.premise_mut();
        p.version = Some("v1".into());
        p.version_tree = Some("t1".into());
        p.main = Some("m1".into());
    }
    s.inbox.notes.push(w);

    // Only main moved on: must say main moved, not files.
    s.repo.main = Some("m2".into());
    assert_eq!(stale_suffix(&s, &s.inbox.notes[0]), texts::MAYBE_STALE_MAIN);

    // Both files and main moved on: must mention both.
    s.repo.version_tree = Some("t2".into());
    assert_eq!(stale_suffix(&s, &s.inbox.notes[0]), texts::MAYBE_STALE_BOTH);

    // Only files moved on: must say files moved.
    s.repo.main = Some("m1".into());
    assert_eq!(stale_suffix(&s, &s.inbox.notes[0]), texts::MAYBE_STALE);
}

#[test]
fn once_plain_note_finishes_all_paths_on_first_delivery() {
    let mut s = DirState::fresh("/w");
    let loud = StubHost { can_carry: true };
    let mut w = Note::new(
        CORE,
        "check-failed",
        false,
        vec!["a.rs".into(), "b.rs".into()],
        texts::CHECK_FAILED_NO_AUTO_LAND.into(),
    );
    w.keep = true;
    w.once = true;
    s.inbox.notes.push(w);

    // Unrelated edit stays silent and leaves the note unfinished.
    assert_eq!(
        say(
            &mut s,
            &loud,
            &event(),
            MAIN,
            &["c.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );
    assert!(!s.note(CORE, "check-failed").unwrap().finished());

    // First matching edit delivers once and finishes the entire note.
    let got = text(say(
        &mut s,
        &loud,
        &event(),
        MAIN,
        &["a.rs".into()],
        Wait::default,
    ));
    assert!(got.contains(texts::CHECK_FAILED_NO_AUTO_LAND), "{got}");
    assert!(s.note(CORE, "check-failed").unwrap().finished());

    // Editing the other file does not repeat it.
    assert_eq!(
        say(
            &mut s,
            &loud,
            &event(),
            MAIN,
            &["b.rs".into()],
            Wait::default
        ),
        Reply::Nothing
    );
}
