//! Convert newly observed CLI facts to once-only file notices. Queuing
//! the notes and acknowledging their revert commit are one state-file update.
use super::{
    delivery::note::{CORE, Note, RecipientSpec},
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

/// The session that landed it is gone. Its own notice waits for it as a plain
/// note, so nobody is woken or restarted for it. Returns the one for whoever
/// touches the files meanwhile, which the author never hears as well.
/// `None` when that was done before, or the notice had no author.
pub fn author_left(note: &mut Note) -> Option<Note> {
    let RecipientSpec::Ids { ids } = &note.to else {
        return None;
    };
    if !note.todo {
        return None;
    }
    let mut files = Note::new(
        RecipientSpec::Shared,
        CORE,
        &format!("{}:files", note.key),
        false,
        note.paths.clone(),
        texts::neutral_revert(&note.text),
    );
    files.once = true;
    files.since = note.since;
    files.read_by = ids.iter().map(|id| (id.clone(), note.since)).collect();
    note.todo = false;
    note.slot = None;
    note.clear_turn_triggers();
    note.due_next_turn = true;
    Some(files)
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
        new_count += 1;
        if rev.author.is_some() && rev.author == rev.reverter {
            continue;
        }
        // Notes are addressed by session id alone, so an id that another host
        // is using here cannot be told apart and counts as no author.
        let owner = rev
            .author
            .as_deref()
            .and_then(|address| address.split_once('/'))
            .filter(|(host, id)| {
                !id.is_empty()
                    && !state.session.roots().any(|root| {
                        root.ended.is_none()
                            && root.id.as_deref() == Some(id)
                            && root.host.as_deref() != Some(host)
                    })
            })
            .map(|(_, id)| id);
        let text = texts::reverted_landing(
            &rev.title,
            &rev.reason,
            &rev.files,
            &rev.landing,
            owner.is_some(),
        );
        let mut note = Note::new(
            owner.map_or(RecipientSpec::Shared, RecipientSpec::one),
            CORE,
            &format!("reverted:{}:{}", rev.revert_commit, rev.landing),
            owner.is_some(),
            rev.files.clone(),
            text,
        );
        note.once = true;
        note.slot = state
            .session
            .roots()
            .find(|root| root.ended.is_none() && owner.is_some() && root.id.as_deref() == owner)
            .map(|root| root.slot);
        if note.slot.is_none()
            && let Some(files) = author_left(&mut note)
        {
            state.put(files, false);
        }

        state.put(note, false);
        overflow_files.extend(rev.files.iter().cloned());
    }
    // Start overflow counting once a baseline `prev_total` is recorded. Each overflow
    // batch uses its own key so consecutive batches do not overwrite each other.
    if let Some(base_total) = prev_total {
        let delta = total.saturating_sub(base_total);
        if new_count == items.len() && !overflow_files.is_empty() && delta > new_count {
            let extra = delta - new_count;
            let files: Vec<String> = overflow_files.into_iter().collect();
            let key = format!("reverted-overflow:{base_total}:{total}");
            let mut note = Note::new(
                RecipientSpec::Shared,
                CORE,
                &key,
                false,
                files,
                texts::reverted_overflow(extra),
            );
            note.once = true;

            state.put(note, false);
        }
    }
}
