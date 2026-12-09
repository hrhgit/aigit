//! Saying words: when the agent changes a file a word hangs on, in the
//! result of that tool call; what it has to act on and never came near, when
//! its turn is over. What is said is worked out from the directory as it is
//! now (`refresh`), so only the newest state is said and conflicts that
//! went away are not.
//!
//! The cost of a call does not grow with what is held: one pass over the
//! words, no aigit command.

use super::caught_up::{CaughtUpPlan, apply_caught_up, caught_up, plan_caught_up};
use super::conflict;
pub use super::deliver_notes::{deliver_notes, say_visitor};
pub use super::handover::{
    PickedWord, clear_waking, finish_picked, hand_over, mark_waking, pick_todos, snapshot_picked,
};
use super::look::Look;
use super::outcome;
use super::place::Place;
use super::premise::Wait;
use super::record;
use super::run::now;
use super::state::DirState;
use super::word::{CORE, TELL, Word, path_matches};
use super::words::{self, Message};
use crate::contract::{HookEvent, Host, Reply};
use aigit_plugin_kit::center::Client;
use std::path::Path;

/// Bring what is to be said up to date with the directory as it is now.
pub fn refresh(state: &mut DirState, place: &Place, _aigit: &Client, look: &Look) {
    if look.main.is_some() {
        state.repo.main = look.main.clone();
    }
    record::switch(state, look);
    let view = look.landing_view();
    outcome::settle(state, place, &view);
    conflict::track_main(state, look);
    caught_up(state, place, look);
    state.inbox.stirred = None;
}

/// Data precomputed outside the directory lock for `wake::apply_refresh` so
/// applying the refresh under the lock runs zero external `aigit`/`git` commands.
pub struct PreparedRefresh {
    pub look: Look,
    pub head: Option<String>,
    pub rejection_files: Option<Vec<String>>,
    pub caught_up: CaughtUpPlan,
}

/// Fetch `aigit status` and compute all `git` data (`head`, rejection files,
/// caught-up diffs/hunks/headings) for a stirred directory OUTSIDE any directory lock.
pub fn prepare_stirred(
    dir: &Path,
    snap_state: &DirState,
    alarm_after: u64,
) -> Option<PreparedRefresh> {
    if !dir.is_dir() {
        return None;
    }
    let dir_place = Place::locate_at(dir)?;
    let aigit = Client::new(&dir_place.root);
    let out = aigit.status().ok()?;
    let look = Look::from(&out);
    let head = record::head_of(&dir_place, &look);
    let view = look.landing_view();
    let rejection_files = outcome::prefetch_failure_files(&dir_place, &view);
    let caught_up = plan_caught_up(snap_state, &dir_place, &look, || alarm_after);
    Some(PreparedRefresh {
        look,
        head,
        rejection_files,
        caught_up,
    })
}

/// Apply a [`PreparedRefresh`] purely in memory (zero external `aigit`/`git` calls).
pub fn apply_prepared_refresh(state: &mut DirState, prepared: PreparedRefresh) {
    if prepared.look.main.is_some() {
        state.repo.main = prepared.look.main.clone();
    }
    record::switch(state, &prepared.look);
    let view = prepared.look.landing_view();
    outcome::settle_precomputed(state, &view, prepared.rejection_files.as_deref());
    conflict::track_main(state, &prepared.look);
    apply_caught_up(state, prepared.caught_up);
    state.inbox.stirred = None;
    record::observe(state, &prepared.look, prepared.head);
}

/// One message from several words: todos first, then notes, each marked
/// with who says it. Each word is paired with the changed targets that
/// triggered it this time (empty when handed over as a whole) and its
/// stale-premise suffix (empty when confirmed or not stale).
pub fn compose<'a>(
    words: impl IntoIterator<Item = (&'a Word, &'a [String], &'static str)>,
) -> Message {
    let mut message = Message::default();
    for (word, changed, suffix) in words {
        let mut text = word.text_for(changed);
        text.push_str(suffix);
        message.add(word.todo, word.from == TELL, &text);
    }
    message
}

pub(super) fn stale_suffix(state: &DirState, word: &Word) -> &'static str {
    if !state.behind(word) && word.checking().is_none() {
        return "";
    }
    words::maybe_stale(word, state.behind_files(word), state.behind_main(word))
}

/// At a moment that can carry words (after a tool, before a model call, at
/// the start of a turn): the words `agent` hears whose files `changed`
/// touched, and those due. When the host cannot carry words at this
/// moment, or a word waits for its teller to confirm it (see `premise.rs`),
/// the touched files wait as due. `wait` is evaluated lazily only when a
/// word actually awaits confirmation (M-08).
pub fn say(
    state: &mut DirState,
    host: &dyn Host,
    event: &HookEvent,
    agent: &str,
    changed: &[String],
    wait: impl FnMut() -> Wait,
) -> Reply {
    say_read(state, host, event, agent, changed, &[], wait)
}

/// The same, after a call that also read `read` whole: words with
/// `read_clears` (`caught-up`) silently clear files the owning agent just read
/// whole (since it now has the latest content), warning only when edited without
/// re-reading first.
pub fn say_read(
    state: &mut DirState,
    host: &dyn Host,
    event: &HookEvent,
    agent: &str,
    changed: &[String],
    read: &[String],
    mut wait: impl FnMut() -> Wait,
) -> Reply {
    let carry = host.can_reply(
        event,
        &Reply::Context {
            text: String::new(),
        },
    );
    let at = now();
    let mut said: Vec<(usize, Vec<String>, &'static str)> = Vec::new();
    for i in 0..state.inbox.words.len() {
        let w = &state.inbox.words[i];
        let unattached_note = w.from == CORE && !w.todo && w.paths.is_empty();
        // `read_clears` (`caught-up`) and unattached one-shot core notes belong
        // strictly to their owning agent so neither superiors nor subagents
        // clear or steal each other's notes (S-13).
        let audible = if (w.read_clears || unattached_note) && w.owner.is_some() {
            w.owner.as_deref() == Some(agent)
        } else {
            state.hears(agent, w.owner.as_deref())
        };
        if w.finished() || w.is_waking(at) || !audible {
            continue;
        }
        if unattached_note {
            if carry {
                state.inbox.words[i].finish(at);
                said.push((i, Vec::new(), ""));
            }
            continue;
        }
        let hit_changed: Vec<String> = w
            .paths
            .iter()
            .filter(|target| {
                changed.iter().any(|f| path_matches(f, target)) && !w.told.contains(target)
            })
            .cloned()
            .collect();
        // Reading a file with `read_clears` (caught-up) silently clears it.
        if w.read_clears && !read.is_empty() {
            clear_read_paths(&mut state.inbox.words[i], read, changed);
        }
        if hit_changed.is_empty() && state.inbox.words[i].due.is_empty() {
            continue;
        }
        if !hit_changed.is_empty() {
            // Triggered by this step: what it recorded is what must be confirmed.
            let tree = state.repo.version_tree.clone();
            if state.inbox.words[i].premise.is_some() || tree.is_some() {
                state.inbox.words[i].set_due_tree(tree);
            }
        }
        // Pure premise check after updating `due_tree` (M-08).
        let held = state.awaits(&state.inbox.words[i])
            && state.is_unconfirmed(&state.inbox.words[i], wait(), at);
        let suffix = stale_suffix(state, &state.inbox.words[i]);
        let w = &mut state.inbox.words[i];
        w.owner.get_or_insert_with(|| agent.to_string());
        if !carry || held {
            queue_due(w, hit_changed);
            continue;
        }
        let mentioned = take_due(w, hit_changed);
        if mentioned.is_empty() {
            continue;
        }
        if w.todo {
            w.finish(at);
        } else {
            w.said.get_or_insert(at);
        }
        said.push((i, mentioned, suffix));
    }
    let message = compose(
        said.iter()
            .map(|(i, files, suffix)| (&state.inbox.words[*i], files.as_slice(), *suffix)),
    );
    state.tidy();
    if message.is_empty() {
        return Reply::Nothing;
    }
    Reply::Context {
        text: message.text(),
    }
}

fn clear_read_paths(w: &mut Word, read: &[String], changed: &[String]) {
    let cleared: Vec<String> = w
        .paths
        .iter()
        .filter(|target| {
            read.iter().any(|f| path_matches(f, target))
                && !changed.iter().any(|f| path_matches(f, target))
                && !w.told.contains(target)
        })
        .cloned()
        .collect();
    for p in cleared {
        w.told.push(p.clone());
        w.due.retain(|d| d != &p);
    }
}

fn queue_due(w: &mut Word, hit_changed: Vec<String>) {
    for p in hit_changed {
        if !w.due.contains(&p) {
            w.due.push(p);
        }
    }
}

fn take_due(w: &mut Word, hit_changed: Vec<String>) -> Vec<String> {
    let due = std::mem::take(&mut w.due);
    w.set_due_tree(None);
    let mut mentioned = Vec::new();
    for p in hit_changed.into_iter().chain(due) {
        if !w.told.contains(&p) {
            w.told.push(p.clone());
            mentioned.push(p);
        }
    }
    mentioned.sort();
    mentioned
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{HostCapabilities, Moment, Output};
    use crate::core::word::{CORE, MAIN, PerFile};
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
            Reply::Continue { reason } => reason,
        }
    }

    #[test]
    fn per_file_word_names_only_touched_and_due_files() {
        let mut s = DirState::fresh("/w");
        let paths = vec!["a.rs".into(), "b.rs".into(), "c.rs".into()];
        let template = "{files} 变了";
        let mut w = Word::new(
            CORE,
            "k",
            false,
            paths.clone(),
            super::super::words::fill_at(template, &paths, &Default::default()),
        );
        w.per_file = Some(PerFile {
            template: template.into(),
            spots: Default::default(),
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

        // Remaining file b.rs is still held and named alone when touched.
        let got = text(say(
            &mut s,
            &loud,
            &event(),
            MAIN,
            &["b.rs".into()],
            Wait::default,
        ));
        assert_eq!(got, "（aigit 附注）`b.rs` 变了");
        assert!(s.word(CORE, "k").is_none());
    }

    #[test]
    fn word_with_read_clears_is_cleared_silently_on_read_and_warns_only_on_edit() {
        let mut s = DirState::fresh("/w");
        let paths = vec!["a.rs".into(), "b.rs".into()];
        let mut w = Word::new(
            CORE,
            "caught-up",
            false,
            paths.clone(),
            words::caught_up(&paths, &Default::default()),
        );
        w.read_clears = true;
        w.per_file = Some(PerFile {
            template: words::CAUGHT_UP_TEMPLATE.into(),
            spots: Default::default(),
        });
        s.put(w, false);
        let other = Word::new(CORE, "o", false, vec!["a.rs".into()], "别的".into());
        s.put(other, false);

        let loud = StubHost { can_carry: true };
        let read_a = ["a.rs".to_string()];
        // Reading a.rs silently clears a.rs from caught-up without saying anything.
        assert_eq!(
            say_read(&mut s, &loud, &event(), MAIN, &[], &read_a, Wait::default),
            Reply::Nothing
        );
        // Editing a.rs afterwards says only the unrelated word, not caught-up.
        let got = text(say(&mut s, &loud, &event(), MAIN, &read_a, Wait::default));
        assert_eq!(got, "（aigit 附注）别的");
        // Editing b.rs (never re-read) warns with CAUGHT_UP_TEMPLATE and finishes the word.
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
        assert!(s.word(CORE, "caught-up").is_none());
    }

    #[test]
    fn directory_prefix_word_matches_files_under_directory_not_siblings() {
        let mut s = DirState::fresh("/w");
        let w = Word::new(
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
        let mut w = Word::new(TELL, "k", true, vec![], "请修".into());
        {
            let p = w.premise_mut();
            p.version = Some("v1".into());
            p.version_tree = Some("t1".into());
            p.main = Some("m1".into());
        }
        s.inbox.words.push(w);

        // Only main moved on: must say main moved, not files.
        s.repo.main = Some("m2".into());
        assert_eq!(stale_suffix(&s, &s.inbox.words[0]), words::MAYBE_STALE_MAIN);

        // Both files and main moved on: must mention both.
        s.repo.version_tree = Some("t2".into());
        assert_eq!(stale_suffix(&s, &s.inbox.words[0]), words::MAYBE_STALE_BOTH);

        // Only files moved on: must say files moved.
        s.repo.main = Some("m1".into());
        assert_eq!(stale_suffix(&s, &s.inbox.words[0]), words::MAYBE_STALE);
    }
}
