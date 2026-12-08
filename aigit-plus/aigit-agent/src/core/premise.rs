//! What words hold for: one set of rules for words worked out from some
//! version of something, the directory's files (`tell --version`) or main
//! (`tell --main`). While that has moved on and their teller has not said
//! them again for the new one, or while the teller says it is checking them
//! again (`tell --checking`), they wait; confirmed, they are said as usual;
//! taken back, never; not confirmed in time, said marked as maybe stale.
//!
//! Telling whether something moved on needs no clock and no command: the
//! directory's newest tree is recorded at each step, and main as aigit said
//! it at the last look (`DirState::main`).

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
    /// What the words were worked out from has moved on in a way that
    /// matters.
    ///
    /// Files: the tree of the words' version is neither that of the newest
    /// version this plugin recorded after the last step, nor that of the
    /// one recorded at the step that changed the files they are due at
    /// (said one step late, they need only hold for what triggered them).
    /// Trees, not commits: a version aigit records on its own with the same
    /// files (catching up with main after this directory's own landing)
    /// changes nothing the words were about.
    ///
    /// Main: the newest main seen is another commit than the words'.
    /// Whether the word's version premise is behind the directory's current files.
    pub fn behind_files(&self, word: &Word) -> bool {
        word.version_tree.is_some()
            && self.version_tree.is_some()
            && word.version_tree != self.version_tree
            && word.version_tree != word.due_tree
    }

    /// Whether the word's main premise is behind the newest main seen.
    pub fn behind_main(&self, word: &Word) -> bool {
        word.main.is_some() && self.main.is_some() && word.main != self.main
    }

    pub fn behind(&self, word: &Word) -> bool {
        self.behind_files(word) || self.behind_main(word)
    }

    /// The word, not done yet, may have to wait for its teller.
    pub fn awaits(&self, word: &Word) -> bool {
        !word.done() && (self.behind(word) || word.checking.is_some())
    }

    /// Word `i` waits for its teller now: it is behind and less than
    /// `confirm` seconds have passed since it was first due while waiting
    /// (noted now if it was not), or its teller said it is checking it
    /// again less than `check` seconds ago.
    pub fn unconfirmed(&mut self, i: usize, wait: Wait, at: u64) -> bool {
        let behind = self.behind(&self.words[i]);
        let word = &mut self.words[i];
        if !behind && word.checking.is_none() {
            return false;
        }
        let since = *word.stale_since.get_or_insert(at);
        let confirm = if behind {
            since.saturating_add(wait.confirm)
        } else {
            0
        };
        let check = word.checking.map_or(0, |c| c.saturating_add(wait.check));
        at < confirm.max(check)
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
        let word = &mut self.words[i];
        let mut moved = false;
        if let Some((commit, tree)) = version {
            moved |= word.version.as_deref() != Some(commit.as_str());
            word.version = Some(commit);
            word.version_tree = Some(tree);
        }
        if let Some(main) = main {
            moved |= word.main.as_deref() != Some(main.as_str());
            word.main = Some(main);
        }
        self.settle(i, moved);
        Some(!self.words[i].done())
    }

    /// The teller looked at word `i` again and spoke: it is not checking
    /// any more, and the wait starts again if what it holds for changed
    /// (or nothing is behind any more).
    pub fn settle(&mut self, i: usize, moved: bool) {
        let behind = self.behind(&self.words[i]);
        let word = &mut self.words[i];
        word.checking = None;
        if moved || !behind {
            word.stale_since = None;
        }
    }

    /// The teller is checking the words under `key` again: they wait from
    /// now. Whether they wait to be said; `None` when there are none.
    pub fn checking(&mut self, from: &str, key: &str, at: u64) -> Option<bool> {
        let i = self.find(from, key)?;
        let word = &mut self.words[i];
        word.checking = Some(at);
        Some(!word.done())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::word::TELL;

    fn state_with(word: Word) -> DirState {
        let mut s = DirState::fresh("/w");
        s.main = Some("m1".into());
        s.words.push(word);
        s
    }

    fn todo() -> Word {
        let mut w = Word::new(TELL, "k", true, vec![], "fix".into());
        w.main = Some("m1".into());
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
        s.main = Some("m2".into());
        assert!(s.unconfirmed(0, WAIT, 1000));
        assert!(s.unconfirmed(0, WAIT, 1009));
        assert!(!s.unconfirmed(0, WAIT, 1010), "the wait is over");
        assert_eq!(s.words[0].stale_since, Some(1000));
        assert_eq!(s.confirm(TELL, "k", None, Some("m2".into())), Some(true));
        assert!(!s.unconfirmed(0, WAIT, 1011));
        assert_eq!(s.words[0].stale_since, None, "confirmed: not stale");
    }

    #[test]
    fn checking_holds_words_until_its_own_limit() {
        let mut s = state_with(todo());
        s.main = Some("m2".into());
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
        assert_eq!(s.words[0].stale_since, None);
        assert_eq!(s.checking(TELL, "none", 1000), None);
    }
}
