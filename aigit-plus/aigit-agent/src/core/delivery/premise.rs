//! What words hold for: one set of rules for words worked out from some
//! version of something, the directory's files (`tell --version`) or main
//! (`tell --main`). While that has moved on and their teller has not said
//! them again for the new one, or while the teller says it is checking them
//! again (`tell --checking`), they wait; confirmed, they are said as usual;
//! taken back, never; not confirmed in time, said marked as maybe stale.
//!
//! Staleness is a pure function of `word.since + wait.confirm` and
//! `checking + wait.check` — no `stale_since` state is persisted.

use super::note::{Note, Premise};
use crate::core::state::DirState;
use crate::core::texts;

/// Single pure evaluation of a note's premise against the directory's current
/// version tree and main commit. Shared by [`premise_unconfirmed`],
/// [`DirState`] premise queries, and [`check_premise`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PremiseCheck {
    pub behind_files: bool,
    pub behind_main: bool,
    pub checking: Option<u64>,
}

impl PremiseCheck {
    pub(super) fn of(
        version_tree: Option<&str>,
        main: Option<&str>,
        premise: Option<&Premise>,
    ) -> Self {
        let Some(p) = premise else {
            return Self::default();
        };
        let behind_files = p.version_tree.is_some()
            && version_tree.is_some()
            && p.version_tree.as_deref() != version_tree
            && p.version_tree != p.due_tree;
        let behind_main = p.main.is_some() && main.is_some() && p.main.as_deref() != main;
        Self {
            behind_files,
            behind_main,
            checking: p.checking,
        }
    }

    pub(super) fn for_state(state: &DirState, note: &Note) -> Self {
        Self::of(
            state.repo.version_tree.as_deref(),
            state.repo.main.as_deref(),
            note.premise.as_ref(),
        )
    }

    pub(super) fn behind(self) -> bool {
        self.behind_files || self.behind_main
    }

    pub(super) fn awaits(self) -> bool {
        self.behind() || self.checking.is_some()
    }

    pub(super) fn unconfirmed(self, since: u64, wait: Wait, at: u64) -> bool {
        if !self.awaits() {
            return false;
        }
        let confirm = if self.behind() {
            since.saturating_add(wait.confirm)
        } else {
            0
        };
        let check = self.checking.map_or(0, |c| c.saturating_add(wait.check));
        at < confirm.max(check)
    }

    pub(super) fn stale_suffix(self, note: &Note) -> &'static str {
        if !self.awaits() {
            return "";
        }
        texts::maybe_stale(note, self.behind_files, self.behind_main)
    }
}

/// Result of checking whether a note's premise allows delivery now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PremiseDelivery {
    /// Still waiting for teller confirmation or `--checking`.
    Wait,
    /// Deliverable now, with optional staleness suffix (`""` if fresh).
    Ready(&'static str),
}

/// Unified premise gate shared by hook delivery, visitor delivery, turn-end
/// handover, and idle wake: lazily evaluates `wait` only when the note awaits
/// confirmation, holds it while unconfirmed, and returns the exact staleness
/// suffix when ready.
pub(super) fn check_premise(
    state: &DirState,
    note: &Note,
    wait: impl FnOnce() -> Wait,
    at: u64,
) -> PremiseDelivery {
    let check = PremiseCheck::for_state(state, note);
    if !check.awaits() {
        return PremiseDelivery::Ready("");
    }
    if check.unconfirmed(note.since, wait(), at) {
        return PremiseDelivery::Wait;
    }
    PremiseDelivery::Ready(check.stale_suffix(note))
}

#[cfg(test)]
pub(super) fn stale_suffix(state: &DirState, note: &Note) -> &'static str {
    PremiseCheck::for_state(state, note).stale_suffix(note)
}

/// Pure premise check shared by `DirState::is_unconfirmed` and lightweight
/// polling in `turn_wait.rs`.
pub fn premise_unconfirmed(
    version_tree: Option<&str>,
    main: Option<&str>,
    since: u64,
    premise: Option<&Premise>,
    wait: Wait,
    at: u64,
) -> bool {
    PremiseCheck::of(version_tree, main, premise).unconfirmed(since, wait, at)
}

/// How long words wait for their teller, in seconds: after what they were
/// worked out from moved on (`aigit-agent.confirmWait`), and after the
/// teller said it is checking them again (`aigit-agent.checkWait`). Zero:
/// nothing waits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wait {
    pub confirm: u64,
    pub check: u64,
}

impl DirState {
    /// Whether the note's version premise is behind the directory's current files.
    pub fn behind_files(&self, note: &Note) -> bool {
        PremiseCheck::for_state(self, note).behind_files
    }

    /// Whether the note's main premise is behind the newest main seen.
    pub fn behind_main(&self, note: &Note) -> bool {
        PremiseCheck::for_state(self, note).behind_main
    }

    pub fn behind(&self, note: &Note) -> bool {
        PremiseCheck::for_state(self, note).behind()
    }

    /// The note, not finished yet, may have to wait for its teller.
    pub fn awaits(&self, note: &Note) -> bool {
        !note.finished() && PremiseCheck::for_state(self, note).awaits()
    }

    /// Pure check: whether `note` waits for its teller at `at`.
    ///
    /// Behind deadline is `note.since + wait.confirm`; active re-check deadline
    /// is `checking + wait.check`.
    pub fn is_unconfirmed(&self, note: &Note, wait: Wait, at: u64) -> bool {
        PremiseCheck::for_state(self, note).unconfirmed(note.since, wait, at)
    }

    /// The teller says the note under `key` still holds for this version
    /// (commit, tree) and this main, each when given. Whether it waits to
    /// be delivered; `None` when there is none.
    pub fn confirm(
        &mut self,
        from: &str,
        key: &str,
        version: Option<(String, String)>,
        main: Option<String>,
    ) -> Option<bool> {
        let i = self.find(from, key)?;
        let mut moved = false;
        if let Some((commit, tree)) = version {
            let p = self.inbox.notes[i].premise_mut();
            moved |= p.version.as_deref() != Some(commit.as_str())
                || p.version_tree.as_deref() != Some(tree.as_str());
            p.version = Some(commit);
            p.version_tree = Some(tree);
        }
        if let Some(main) = main {
            let p = self.inbox.notes[i].premise_mut();
            moved |= p.main.as_deref() != Some(main.as_str());
            p.main = Some(main);
        }
        self.settle(i, moved);
        Some(!self.inbox.notes[i].finished())
    }

    /// The teller looked at note `i` again and spoke: it is no longer checking.
    /// When the premise moved, any in-flight receipt or wake lease for the older
    /// fingerprint can no longer confirm and is cleared immediately.
    pub fn settle(&mut self, i: usize, moved: bool) {
        let w = &mut self.inbox.notes[i];
        let was_finished = w.finished();
        if let Some(p) = &mut w.premise {
            p.checking = None;
        }
        if moved {
            w.invalidate_inflight();
            // A premise refresh does not reopen a note that every addressed
            // recipient already received. Unfinished multi-recipient notes
            // must still be offered to the remaining recipients.
            if !was_finished {
                w.read_by.clear();
            }
        }
    }

    /// The teller is checking the note under `key` again: it waits from
    /// now. Whether it waits to be delivered; `None` when there is none.
    pub fn checking(&mut self, from: &str, key: &str, at: u64) -> Option<bool> {
        let i = self.find(from, key)?;
        self.inbox.notes[i].premise_mut().checking = Some(at);
        Some(!self.inbox.notes[i].finished())
    }
}

#[cfg(test)]
mod tests {
    use super::super::note::TELL;
    use super::*;

    fn state_with(note: Note) -> DirState {
        let mut s = DirState::fresh("/w");
        s.repo.main = Some("m1".into());
        s.inbox.notes.push(note);
        s
    }

    fn todo() -> Note {
        let mut w = Note::new(
            crate::core::delivery::note::RecipientSpec::one(""),
            TELL,
            "k",
            true,
            vec![],
            "fix".into(),
        );
        w.since = 1000;
        w.premise_mut().main = Some("m1".into());
        w
    }

    const WAIT: Wait = Wait {
        confirm: 10,
        check: 100,
    };

    #[test]
    fn main_moving_on_waits_for_confirmation() {
        let mut s = state_with(todo());
        assert!(!s.is_unconfirmed(&s.inbox.notes[0], WAIT, 1000));
        s.repo.main = Some("m2".into());
        assert!(s.is_unconfirmed(&s.inbox.notes[0], WAIT, 1000));
        assert!(s.is_unconfirmed(&s.inbox.notes[0], WAIT, 1009));
        assert!(
            !s.is_unconfirmed(&s.inbox.notes[0], WAIT, 1010),
            "the wait is over"
        );
        assert_eq!(s.confirm(TELL, "k", None, Some("m2".into())), Some(true));
        assert!(!s.is_unconfirmed(&s.inbox.notes[0], WAIT, 1011));
        assert!(!s.awaits(&s.inbox.notes[0]), "confirmed: not awaiting");
    }

    #[test]
    fn checking_waits_until_its_own_limit() {
        let mut s = state_with(todo());
        s.repo.main = Some("m2".into());
        assert_eq!(s.checking(TELL, "k", 1000), Some(true));
        assert!(
            s.is_unconfirmed(&s.inbox.notes[0], WAIT, 1050),
            "past confirmWait, still checking"
        );
        assert!(
            !s.is_unconfirmed(&s.inbox.notes[0], WAIT, 1100),
            "past checkWait"
        );
        // Checking with nothing moved on waits too.
        let mut s = state_with(todo());
        s.checking(TELL, "k", 1000);
        assert!(s.is_unconfirmed(&s.inbox.notes[0], WAIT, 1001));
        s.confirm(TELL, "k", None, Some("m1".into()));
        assert!(!s.is_unconfirmed(&s.inbox.notes[0], WAIT, 1002));
        assert_eq!(s.checking(TELL, "none", 1000), None);
    }
}
