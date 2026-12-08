//! What words hold for: one set of rules for words worked out from some
//! version of something, the directory's files (`tell --version`) or main
//! (`tell --main`). While that has moved on and their teller has not said
//! them again for the new one, or while the teller says it is checking them
//! again (`tell --checking`), they wait; confirmed, they are said as usual;
//! taken back, never; not confirmed in time, said marked as maybe stale.
//!
//! Telling whether something moved on needs no clock and no command: the
//! directory's newest tree is recorded at each step, and main as aigit said
//! it at the last look (`DirState::repo.main`).

use super::state::DirState;
use super::word::Word;

/// How long words wait for their teller, in seconds: after what they were
/// worked out from moved on (`aigit-agent.confirmWait`), and after the
/// teller said it is checking them again (`aigit-agent.checkWait`). Zero:
/// nothing waits.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Wait {
    pub confirm: u64,
    pub check: u64,
}

impl DirState {
    /// Whether the word's version premise is behind the directory's current files.
    pub fn behind_files(&self, word: &Word) -> bool {
        let Some(p) = &word.premise else {
            return false;
        };
        p.version_tree.is_some()
            && self.repo.version_tree.is_some()
            && p.version_tree != self.repo.version_tree
            && p.version_tree != p.due_tree
    }

    /// Whether the word's main premise is behind the newest main seen.
    pub fn behind_main(&self, word: &Word) -> bool {
        let Some(p) = &word.premise else {
            return false;
        };
        p.main.is_some() && self.repo.main.is_some() && p.main != self.repo.main
    }

    pub fn behind(&self, word: &Word) -> bool {
        self.behind_files(word) || self.behind_main(word)
    }

    /// The word, not done yet, may have to wait for its teller.
    pub fn awaits(&self, word: &Word) -> bool {
        !word.done() && (self.behind(word) || word.checking().is_some())
    }

    /// Read-only check whether `word` would wait for its teller at `at`
    /// without mutating `stale_since` (used by `status.rs` to avoid cloning `DirState`).
    pub fn is_unconfirmed(&self, word: &Word, wait: Wait, at: u64) -> bool {
        let behind = self.behind(word);
        let checking = word.checking();
        if !behind && checking.is_none() {
            return false;
        }
        let since = word.stale_since().unwrap_or(at);
        let confirm = if behind {
            since.saturating_add(wait.confirm)
        } else {
            0
        };
        let check = checking.map_or(0, |c| c.saturating_add(wait.check));
        at < confirm.max(check)
    }

    /// Word `i` waits for its teller now: it is behind and less than
    /// `confirm` seconds have passed since it was first due while waiting
    /// (noted now if it was not), or its teller said it is checking it
    /// again less than `check` seconds ago. When neither behind nor checking,
    /// any earlier `stale_since` mark is cleared (M-09).
    pub fn unconfirmed(&mut self, i: usize, wait: Wait, at: u64) -> bool {
        let behind = self.behind(&self.inbox.words[i]);
        let checking = self.inbox.words[i].checking();
        if !behind && checking.is_none() {
            self.clear_stale(i);
            return false;
        }
        let p = self.inbox.words[i].premise_mut();
        let since = *p.stale_since.get_or_insert(at);
        let confirm = if behind {
            since.saturating_add(wait.confirm)
        } else {
            0
        };
        let check = checking.map_or(0, |c| c.saturating_add(wait.check));
        at < confirm.max(check)
    }

    /// Clear `stale_since` on word `i` when its premise is no longer behind or checking.
    pub fn clear_stale(&mut self, i: usize) {
        if let Some(p) = &mut self.inbox.words[i].premise {
            p.stale_since = None;
        }
    }

    /// The teller says the words under `key` still hold for this version
    /// (commit, tree) and this main, each when given. Whether they wait to
    /// be said; `None` when there are none.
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
            let p = self.inbox.words[i].premise_mut();
            moved |= p.version.as_deref() != Some(commit.as_str());
            p.version = Some(commit);
            p.version_tree = Some(tree);
        }
        if let Some(main) = main {
            let p = self.inbox.words[i].premise_mut();
            moved |= p.main.as_deref() != Some(main.as_str());
            p.main = Some(main);
        }
        self.settle(i, moved);
        Some(!self.inbox.words[i].done())
    }

    /// The teller looked at word `i` again and spoke: it is not checking
    /// any more, and the wait starts again if what it holds for changed
    /// (or nothing is behind any more).
    pub fn settle(&mut self, i: usize, moved: bool) {
        let behind = self.behind(&self.inbox.words[i]);
        if let Some(p) = &mut self.inbox.words[i].premise {
            p.checking = None;
            if moved || !behind {
                p.stale_since = None;
            }
        }
    }

    /// The teller is checking the words under `key` again: they wait from
    /// now. Whether they wait to be said; `None` when there are none.
    pub fn checking(&mut self, from: &str, key: &str, at: u64) -> Option<bool> {
        let i = self.find(from, key)?;
        self.inbox.words[i].premise_mut().checking = Some(at);
        Some(!self.inbox.words[i].done())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::word::TELL;

    fn state_with(word: Word) -> DirState {
        let mut s = DirState::fresh("/w");
        s.repo.main = Some("m1".into());
        s.inbox.words.push(word);
        s
    }

    fn todo() -> Word {
        let mut w = Word::new(TELL, "k", true, vec![], "fix".into());
        w.premise_mut().main = Some("m1".into());
        w
    }

    const WAIT: Wait = Wait {
        confirm: 10,
        check: 100,
    };

    #[test]
    fn main_moving_on_holds_words_until_confirmed() {
        let mut s = state_with(todo());
        assert!(!s.unconfirmed(0, WAIT, 1000));
        s.repo.main = Some("m2".into());
        assert!(s.is_unconfirmed(&s.inbox.words[0], WAIT, 1000));
        assert!(s.unconfirmed(0, WAIT, 1000));
        assert!(s.unconfirmed(0, WAIT, 1009));
        assert!(!s.unconfirmed(0, WAIT, 1010), "the wait is over");
        assert_eq!(s.inbox.words[0].stale_since(), Some(1000));
        assert_eq!(s.confirm(TELL, "k", None, Some("m2".into())), Some(true));
        assert!(!s.unconfirmed(0, WAIT, 1011));
        assert_eq!(s.inbox.words[0].stale_since(), None, "confirmed: not stale");
    }

    #[test]
    fn checking_holds_words_until_its_own_limit() {
        let mut s = state_with(todo());
        s.repo.main = Some("m2".into());
        assert_eq!(s.checking(TELL, "k", 1000), Some(true));
        assert!(
            s.unconfirmed(0, WAIT, 1050),
            "past confirmWait, still checking"
        );
        assert!(!s.unconfirmed(0, WAIT, 1100), "past checkWait");
        // Checking with nothing moved on holds the words too.
        let mut s = state_with(todo());
        s.checking(TELL, "k", 1000);
        assert!(s.unconfirmed(0, WAIT, 1001));
        s.confirm(TELL, "k", None, Some("m1".into()));
        assert!(!s.unconfirmed(0, WAIT, 1002));
        assert_eq!(s.inbox.words[0].stale_since(), None);
        assert_eq!(s.checking(TELL, "none", 1000), None);
    }
}
