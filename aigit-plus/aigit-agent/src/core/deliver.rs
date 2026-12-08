//! Saying words: when the agent changes a file a word hangs on, in the
//! result of that tool call; what it has to act on and never came near, when
//! its turn is over. What is said is worked out from the directory as it is
//! now (`refresh`), so only the newest state is said and conflicts that
//! went away are not.
//!
//! The cost of a call does not grow with what is held: one pass over the
//! words, no aigit command.

use super::caught_up::caught_up;
use super::conflict;
use super::look::Look;
use super::outcome;
use super::place::Place;
use super::premise::Wait;
use super::record;
use super::run::{Aigit, now};
use super::state::DirState;
use super::word::{TELL, Word, path_matches};
use super::words::{self, Message};
use crate::contract::{HookEvent, Host, Reply};
use std::path::Path;

/// Bring what is to be said up to date with the directory as it is now.
pub fn refresh(state: &mut DirState, place: &Place, aigit: &Aigit, look: &Look) {
    if look.main.is_some() {
        state.repo.main = look.main.clone();
    }
    outcome::results(state, aigit, Some(look));
    record::switch(state, look);
    conflict::track_main(state, look);
    caught_up(state, place, look);
    state.inbox.stirred = None;
}

/// Fetch `aigit status` for a stirred directory without holding a directory state lock.
pub fn fetch_stirred(dir: &Path) -> Option<(Place, Aigit, Look)> {
    if !dir.is_dir() {
        return None;
    }
    let aigit = Aigit::new(dir);
    let dir_place = Place::locate(dir)?;
    let out = aigit.status().ok()?;
    Some((dir_place, aigit, Look::from(&out)))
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

fn stale_suffix(state: &DirState, word: &Word) -> &'static str {
    if word.stale_since().is_none() {
        return "";
    }
    words::maybe_stale(word, state.behind_files(word), state.behind_main(word))
}

/// At a moment that can carry words (after a tool, before a model call, at
/// the start of a turn): the words `agent` hears whose files `changed`
/// touched, and those due. When the host cannot carry words at this
/// moment, or a word waits for its teller to confirm it (see `premise.rs`),
/// the touched files wait as due.
pub fn say(
    state: &mut DirState,
    host: &dyn Host,
    event: &HookEvent,
    agent: &str,
    changed: &[String],
    wait: Wait,
) -> Reply {
    say_read(state, host, event, agent, changed, &[], wait)
}

/// The same, after a call that also read `read` whole: words with
/// `read_clears` (`caught-up`) silently clear files the agent just read
/// (since it now has the latest content), warning only when edited without
/// re-reading first.
pub fn say_read(
    state: &mut DirState,
    host: &dyn Host,
    event: &HookEvent,
    agent: &str,
    changed: &[String],
    read: &[String],
    wait: Wait,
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
        if w.done() || w.is_waking(at) || !state.hears(agent, w.owner.as_deref()) {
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
            if !cleared.is_empty() {
                let w = &mut state.inbox.words[i];
                for p in cleared {
                    w.told.push(p.clone());
                    w.due.retain(|d| d != &p);
                }
            }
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
        let held = state.unconfirmed(i, wait, at);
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
        w.said.get_or_insert(at);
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

/// Pick the unsaid todos owned by `mine` that are not waiting for their
/// teller to confirm them (see `premise.rs`) and not currently in-flight to a
/// host wake call, and render them into one message. Shared by turn-end
/// handover and waking an idle session.
pub fn pick_todos(
    state: &mut DirState,
    mine: impl Fn(Option<&str>) -> bool,
    wait: Wait,
    at: u64,
) -> Option<(Vec<usize>, String)> {
    let unsaid = state.unsaid_todos(mine);
    let picked: Vec<usize> = unsaid
        .into_iter()
        .filter(|&i| !state.inbox.words[i].is_waking(at) && !state.unconfirmed(i, wait, at))
        .collect();
    if picked.is_empty() {
        return None;
    }
    let text = compose(picked.iter().map(|&i| {
        (
            &state.inbox.words[i],
            [].as_slice(),
            stale_suffix(state, &state.inbox.words[i]),
        )
    }))
    .text();
    Some((picked, text))
}

/// Identity snapshot of a picked todo so it can be matched safely after
/// releasing and re-acquiring the directory state lock around external wake I/O.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedWord {
    pub from: String,
    pub key: String,
    pub text: String,
    pub paths: Vec<String>,
}

/// Snapshot the identities of words at `indices`.
pub fn snapshot_picked(state: &DirState, indices: &[usize]) -> Vec<PickedWord> {
    indices
        .iter()
        .filter_map(|&i| state.inbox.words.get(i))
        .map(|w| PickedWord {
            from: w.from.clone(),
            key: w.key.clone(),
            text: w.text.clone(),
            paths: w.paths.clone(),
        })
        .collect()
}

/// Mark `indices` as currently in-flight for an external wake call until `until`.
pub fn mark_waking(state: &mut DirState, indices: &[usize], until: u64) {
    for &i in indices {
        if let Some(w) = state.inbox.words.get_mut(i) {
            w.waking_until = Some(until);
        }
    }
}

/// Clear in-flight wake leases on words matching `picked`.
pub fn clear_waking(state: &mut DirState, picked: &[PickedWord]) {
    for item in picked {
        if let Some(w) = state.inbox.words.iter_mut().find(|w| {
            w.from == item.from && w.key == item.key && w.text == item.text && w.paths == item.paths
        }) {
            w.waking_until = None;
        }
    }
}

/// Mark the picked todos as handed over and drop finished non-kept words.
pub fn finish_todos(state: &mut DirState, picked: &[usize], at: u64) {
    for &i in picked {
        state.inbox.words[i].finish(at);
    }
    state.tidy();
}

/// Mark todos that still match `picked` as handed over after re-locking.
/// If a word was replaced with new text/paths or cleared meanwhile, it is left alone.
pub fn finish_picked(state: &mut DirState, picked: &[PickedWord], at: u64) {
    for item in picked {
        if let Some(w) = state.inbox.words.iter_mut().find(|w| {
            w.from == item.from
                && w.key == item.key
                && w.text == item.text
                && w.paths == item.paths
                && !w.done()
        }) {
            w.finish(at);
        }
    }
    state.tidy();
}

/// At the end of a turn: hand over, as one request to go on, the todos
/// `mine` picks that were never said, except those waiting for their
/// teller to confirm them (see `premise.rs`). Not when the turn was
/// itself kept going, or the host cannot keep it going: they wait for the
/// next end.
pub fn hand_over(
    state: &mut DirState,
    host: &dyn Host,
    event: &HookEvent,
    mine: impl Fn(Option<&str>) -> bool,
    wait: Wait,
) -> Reply {
    if event.turn_end.as_ref().is_some_and(|t| t.continued) {
        return Reply::Nothing;
    }
    let at = now();
    let Some((picked, reason)) = pick_todos(state, mine, wait, at) else {
        return Reply::Nothing;
    };
    let reply = Reply::Continue { reason };
    if !host.can_reply(event, &reply) {
        return Reply::Nothing;
    }
    finish_todos(state, &picked, at);
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{Moment, Output};
    use crate::core::word::{CORE, MAIN, PerFile};
    use serde_json::{Value, json};

    struct StubHost {
        can_carry: bool,
    }

    impl Host for StubHost {
        fn name(&self) -> &'static str {
            "stub"
        }

        fn parse(
            &self,
            _hook: Option<&str>,
            _payload: &Value,
        ) -> Result<Option<HookEvent>, String> {
            Ok(None)
        }

        // Required by the trait; `can_reply` and `render` below decide.
        fn context_at(&self) -> &'static [Moment] {
            &[]
        }

        fn body(&self, _event: &HookEvent, _reply: &Reply) -> Option<Value> {
            None
        }

        fn can_reply(&self, _event: &HookEvent, reply: &Reply) -> bool {
            match reply {
                Reply::Context { .. } => self.can_carry,
                _ => false,
            }
        }

        fn render(&self, _event: &HookEvent, _reply: &Reply) -> Output {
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
                Wait::default()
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
            Wait::default(),
        ));
        assert_eq!(got, "（aigit 附注）`a.rs`、`c.rs` 变了");

        // Remaining file b.rs is still held and named alone when touched.
        let got = text(say(
            &mut s,
            &loud,
            &event(),
            MAIN,
            &["b.rs".into()],
            Wait::default(),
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
            say_read(&mut s, &loud, &event(), MAIN, &[], &read_a, Wait::default()),
            Reply::Nothing
        );
        // Editing a.rs afterwards says only the unrelated word, not caught-up.
        let got = text(say(&mut s, &loud, &event(), MAIN, &read_a, Wait::default()));
        assert_eq!(got, "（aigit 附注）别的");
        // Editing b.rs (never re-read) warns with CAUGHT_UP_TEMPLATE and finishes the word.
        let got = text(say(
            &mut s,
            &loud,
            &event(),
            MAIN,
            &["b.rs".into()],
            Wait::default(),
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
                Wait::default()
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
            Wait::default(),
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
                Wait::default()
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
            p.stale_since = Some(10);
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
