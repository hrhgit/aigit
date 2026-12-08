//! Main brought into the directory: a note hung on the files whose content
//! in the directory changed, said when the agent changes one of them, and
//! not for those it reads again after the merge.

use super::brought::brought;
use super::look::Look;
use super::place::Place;
use super::run::git;
use super::state::DirState;
use super::word::{CORE, Word};
use super::words;

const CAUGHT_UP: &str = "caught-up";

/// Only files whose content in the directory changed, and only what in
/// them is not the agent's own (`brought.rs`): main catching up with what
/// the directory already held (its own landing brought back, perhaps
/// changed further since) is not said. With no version recorded, the
/// directory held main as it was. Stretches not yet said all go into one
/// note: files left from the last one, and the new (where in a file is
/// the newest stretch's, when both have it).
pub fn caught_up(state: &mut DirState, place: &Place, look: &Look) {
    let (Some(from), Some(base)) = (look.caught_up_from.clone(), look.base.clone()) else {
        state.caught_told = None;
        return;
    };
    let start = match &state.caught_told {
        Some((told_from, told_to)) if *told_from == from => told_to.clone(),
        _ => from.clone(),
    };
    if start == base {
        return;
    }
    // A version git no longer has: compared with main as it was.
    let before = state.recorded.clone().filter(|v| {
        git(
            &place.root,
            &["rev-parse", "--verify", "-q", &format!("{v}^{{commit}}")],
        )
        .is_ok()
    });
    let mut spots = brought(place, &start, before.as_deref(), &base);
    state.caught_told = Some((from, base));
    if spots.is_empty() {
        return;
    }
    if let Some(old) = state.word(CORE, CAUGHT_UP) {
        for p in old.paths.iter().filter(|p| !old.told.contains(p)) {
            let spot = old.spots.get(p).cloned().unwrap_or_default();
            spots.entry(p.clone()).or_insert(spot);
        }
    }
    let files: Vec<String> = spots.keys().cloned().collect();
    state.withdraw(CORE, CAUGHT_UP);
    let text = words::caught_up(&files, &spots);
    let mut word = Word::new(CORE, CAUGHT_UP, false, files, text);
    word.said_on_read = true;
    word.per_file = Some(words::CAUGHT_UP_TEMPLATE.into());
    word.spots = spots;
    state.put(word, false);
}
