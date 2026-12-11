//! Once-only notices keyed by the landing commit, shared by all delivery boundaries.
use super::note::{CORE, MAIN, Note};
use super::snapshot::RevertedItem;
use super::state::DirState;
use super::texts;

pub fn is_reverted_key(key: &str) -> bool {
    key.starts_with("reverted:")
}

pub fn notify(state: &mut DirState, items: &[RevertedItem]) {
    for rev in items {
        let key = format!("reverted:{}", rev.landing);
        if state.note(CORE, &key).is_some_and(|n| n.finished()) {
            continue;
        }
        let text = texts::reverted_landing(&rev.title, &rev.reason, &rev.files, &rev.landing);
        if state.note(CORE, &key).is_some_and(|n| n.text == text) {
            continue;
        }
        let mut note = Note::new(CORE, &key, true, rev.files.clone(), text);
        note.keep = true;
        note.owner = Some(MAIN.into());
        state.put(note, false);
    }
}
