//! Convert newly observed CLI facts to ordinary once-only file todos. Queuing
//! the notes and acknowledging their revert commit are one state-file update.
use super::{
    note::{CORE, MAIN, Note},
    snapshot::RevertedItem,
    state::DirState,
    texts,
};
use std::collections::BTreeSet;

fn put_without_last_files_due(state: &mut DirState, note: Note) {
    let key = note.key.clone();
    if state.put(note, false)
        && let Some(i) = state.find(CORE, &key)
    {
        state.inbox.notes[i].due.clear();
        state.inbox.notes[i].set_due_tree(None);
    }
}

pub fn notify(state: &mut DirState, items: &[RevertedItem], total: usize) {
    let current: BTreeSet<_> = items.iter().map(|r| r.revert_commit.clone()).collect();
    let prev_total = state.inbox.reverted_total.replace(total);
    let Some(previous) = state.inbox.reverted_seen.replace(current) else {
        return;
    };
    let mut new_count = 0usize;
    let mut overflow_files = BTreeSet::new();
    for rev in items
        .iter()
        .filter(|r| !previous.contains(&r.revert_commit))
    {
        if super::compat::already_queued(state, rev) {
            continue;
        }
        let text = texts::reverted_landing(&rev.title, &rev.reason, &rev.files, &rev.landing);
        let mut note = Note::new(
            CORE,
            &format!("reverted:{}:{}", rev.revert_commit, rev.landing),
            true,
            rev.files.clone(),
            text,
        );
        note.once = true;
        note.owner = Some(MAIN.into());
        put_without_last_files_due(state, note);
        overflow_files.extend(rev.files.iter().cloned());
        new_count += 1;
    }
    let base_total = prev_total.unwrap_or(state.inbox.legacy_landings.len());
    let delta = total.saturating_sub(base_total);
    if new_count == items.len() && !items.is_empty() && delta > new_count {
        let extra = delta - new_count;
        let files: Vec<String> = overflow_files.into_iter().collect();
        let mut note = Note::new(
            CORE,
            "reverted-overflow",
            true,
            files,
            texts::reverted_overflow(extra),
        );
        note.once = true;
        note.owner = Some(MAIN.into());
        put_without_last_files_due(state, note);
    }
    state.inbox.legacy_landings.clear();
}
