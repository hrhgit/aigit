//! Convert newly observed CLI facts to once-only file notices. Queuing
//! the notes and acknowledging their revert commit are one state-file update.
use super::{
    delivery::note::{CORE, MAIN, Note},
    snapshot::RevertedItem,
    state::DirState,
    texts,
};
use std::collections::BTreeSet;

/// Whether `key` identifies a reverted-landing notice or overflow summary.
pub fn is_key(key: &str) -> bool {
    key.starts_with("reverted:")
        || key == "reverted-overflow"
        || key.starts_with("reverted-overflow:")
}

/// Whether `note` is a core reverted-landing notice or overflow summary.
pub fn is_note(note: &Note) -> bool {
    note.from == CORE && is_key(&note.key)
}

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
    // Reverts arriving after SessionEnd are informational file notes (`todo = false`)
    // so they never trigger a `session_ended` alarm or decision card and wait for
    // the next session to touch related files (W19).
    let active_session = state.session.ended.is_none();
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
            active_session,
            rev.files.clone(),
            text,
        );
        note.once = true;
        note.owner = Some(MAIN.into());
        put_without_last_files_due(state, note);
        overflow_files.extend(rev.files.iter().cloned());
        new_count += 1;
    }
    // Start overflow counting from the migration baseline (`prev_total == None`
    // after upgrading from format 9 emits no false overflow, W21). Each overflow
    // batch uses its own key so consecutive batches do not overwrite each other.
    if let Some(base_total) = prev_total {
        let delta = total.saturating_sub(base_total);
        if new_count == items.len() && !items.is_empty() && delta > new_count {
            let extra = delta - new_count;
            let files: Vec<String> = overflow_files.into_iter().collect();
            let key = format!("reverted-overflow:{base_total}:{total}");
            let mut note = Note::new(
                CORE,
                &key,
                active_session,
                files,
                texts::reverted_overflow(extra),
            );
            note.once = true;
            note.owner = Some(MAIN.into());
            put_without_last_files_due(state, note);
        }
    }
    super::compat::clear_legacy_landings(state);
}
