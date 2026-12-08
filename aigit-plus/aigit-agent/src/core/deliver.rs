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
use super::place::Place;
use super::premise::Wait;
use super::run::{Aigit, now};
use super::state::DirState;
use super::timing;
use super::word::{TELL, Word};
use super::words::{self, Message};
use crate::contract::{HookEvent, Host, Reply};
use std::path::Path;

/// Bring what is to be said up to date with the directory as it is now.
pub fn refresh(state: &mut DirState, place: &Place, aigit: &Aigit, look: &Look) {
    if look.main.is_some() {
        state.main = look.main.clone();
    }
    conflict::track_main(state, look);
    caught_up(state, place, look);
    timing::results(state, aigit, Some(look));
    state.stirred = None;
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

/// If events marked this directory (`stirred`), ask aigit how it looks now
/// and bring what is to be said up to date. Returns whether it refreshed.
pub fn refresh_stirred(state: &mut DirState) -> bool {
    if state.stirred.is_none() {
        return false;
    }
    let Some((dir_place, aigit, look)) = fetch_stirred(Path::new(&state.dir)) else {
        return false;
    };
    refresh(state, &dir_place, &aigit, &look);
    true
}

/// One message from several words: todos first, then notes, each marked
/// with who says it. Each word is paired with the files that triggered it
/// this time (empty when handed over as a whole).
pub fn compose<'a>(words: impl IntoIterator<Item = (&'a Word, &'a [String])>) -> Message {
    let mut message = Message::default();
    for (word, files) in words {
        let mut text = word.text_for(files);
        // Waited for its teller to say it again for the newest version, in vain.
        if word.stale_since.is_some() {
            text.push_str(words::maybe_stale(word));
        }
        message.add(word.todo, word.from == TELL, &text);
    }
    message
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

/// The same, after a call that also read `read` whole: words said when
/// their file is read again (`said_on_read`: main changed it) count those
/// files as touched.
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
    let mut said: Vec<(usize, Vec<String>)> = Vec::new();
    for i in 0..state.words.len() {
        let w = &state.words[i];
        if w.done() || !state.hears(agent, w.owner.as_deref()) {
            continue;
        }
        let hit: Vec<String> = w
            .paths
            .iter()
            .filter(|p| changed.contains(p) || (w.said_on_read && read.contains(p)))
            .filter(|p| !w.told.contains(p))
            .cloned()
            .collect();
        if hit.is_empty() && w.due.is_empty() {
            continue;
        }
        if !hit.is_empty() {
            // Triggered by this step: what it recorded is what must be confirmed.
            state.words[i].due_tree = state.version_tree.clone();
        }
        let held = state.unconfirmed(i, wait, at);
        let w = &mut state.words[i];
        w.owner.get_or_insert_with(|| agent.to_string());
        if !carry || held {
            for p in hit {
                if !w.due.contains(&p) {
                    w.due.push(p);
                }
            }
            continue;
        }
        let due = std::mem::take(&mut w.due);
        w.due_tree = None;
        let mut mentioned = Vec::new();
        for p in hit.into_iter().chain(due) {
            if !w.told.contains(&p) {
                w.told.push(p.clone());
                mentioned.push(p);
            }
        }
        if mentioned.is_empty() {
            continue;
        }
        mentioned.sort();
        w.said.get_or_insert(at);
        said.push((i, mentioned));
    }
    let message = compose(
        said.iter()
            .map(|(i, files)| (&state.words[*i], files.as_slice())),
    );
    state.tidy();
    if message.is_empty() {
        return Reply::Nothing;
    }
    Reply::Context {
        text: message.text(),
    }
}

/// Pick the unsaid todos owned by `mine` that are not waiting for their
/// teller to confirm them (see `premise.rs`), and render them into one
/// message. Shared by turn-end handover and waking an idle session.
pub fn pick_todos(
    state: &mut DirState,
    mine: impl Fn(Option<&str>) -> bool,
    wait: Wait,
    at: u64,
) -> Option<(Vec<usize>, String)> {
    let unsaid = state.unsaid_todos(mine);
    let picked: Vec<usize> = unsaid
        .into_iter()
        .filter(|&i| !state.unconfirmed(i, wait, at))
        .collect();
    if picked.is_empty() {
        return None;
    }
    let text = compose(picked.iter().map(|&i| (&state.words[i], [].as_slice()))).text();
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
        .filter_map(|&i| state.words.get(i))
        .map(|w| PickedWord {
            from: w.from.clone(),
            key: w.key.clone(),
            text: w.text.clone(),
            paths: w.paths.clone(),
        })
        .collect()
}

/// Mark the picked todos as handed over and drop finished non-kept words.
pub fn finish_todos(state: &mut DirState, picked: &[usize], at: u64) {
    for &i in picked {
        state.words[i].finish(at);
    }
    state.tidy();
}

/// Mark todos that still match `picked` as handed over after re-locking.
/// If a word was replaced with new text/paths or cleared meanwhile, it is left alone.
pub fn finish_picked(state: &mut DirState, picked: &[PickedWord], at: u64) {
    for item in picked {
        if let Some(w) = state.words.iter_mut().find(|w| {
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
    use crate::core::word::{CORE, MAIN};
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
        w.per_file = Some(template.into());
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
    fn word_said_on_read_is_said_when_its_file_is_read() {
        let mut s = DirState::fresh("/w");
        let mut whole = Word::new(
            CORE,
            "w",
            false,
            vec!["a.rs".into(), "b.rs".into()],
            "整条：`a.rs`、`b.rs`".into(),
        );
        whole.said_on_read = true;
        s.put(whole, false);
        let mut other = Word::new(CORE, "o", false, vec!["a.rs".into()], "别的".into());
        other.keep = false;
        s.put(other, false);

        let loud = StubHost { can_carry: true };
        let read = ["a.rs".to_string()];
        // Reading a.rs says the word said on read, not the other one.
        let got = text(say_read(
            &mut s,
            &loud,
            &event(),
            MAIN,
            &[],
            &read,
            Wait::default(),
        ));
        assert_eq!(got, "（aigit 附注）整条：`a.rs`、`b.rs`");
        // Read again: said already.
        let got = say_read(&mut s, &loud, &event(), MAIN, &[], &read, Wait::default());
        assert_eq!(got, Reply::Nothing);
        // Changing a.rs says the other one.
        let got = text(say(&mut s, &loud, &event(), MAIN, &read, Wait::default()));
        assert_eq!(got, "（aigit 附注）别的");
    }
}
