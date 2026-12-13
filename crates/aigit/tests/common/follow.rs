//! Read a directory and its current target in one snapshot, without waking a runner.
use super::Lab;
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::path::Path;

impl Lab {
    /// A checked round can also mean the directory was deferred. Check HEAD
    /// and file contents separately when asserting successful catch-up.
    pub fn checked_follow(
        &self,
        dir: &Path,
        expected_main: &str,
    ) -> rusqlite::Result<Option<String>> {
        let gitdir = self.git(dir, &["rev-parse", "--absolute-git-dir"]);
        let id = fs::read_to_string(Path::new(&gitdir).join("aigit-dir-id")).unwrap();
        let db = Connection::open_with_flags(
            self.data().join("cli/state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        db.query_row(
            "SELECT d.reason FROM follow_target t JOIN follow_dir d ON d.dir_id=?1
             WHERE t.id=1 AND t.main=?2 AND d.checked=t.round AND d.poke IS NULL",
            [id.trim(), expected_main],
            |r| r.get(0),
        )
    }

    pub fn follow_reason(&self, dir: &Path, main: &str) -> Option<String> {
        self.checked_follow(dir, main)
            .unwrap_or_else(|e| panic!("{} did not settle {main}: {e}", dir.display()))
    }

    pub fn assert_followed(&self, dir: &Path, main: &str) {
        assert_eq!(self.follow_reason(dir, main), None, "{}", dir.display());
    }

    /// An asynchronous worker writes HEAD before it settles the directory row.
    pub fn wait_followed(&self, dir: &Path, main: &str) {
        self.wait_until_ok(
            &format!("{} to acknowledge {main}", dir.display()),
            || match self.checked_follow(dir, main) {
                Ok(None) => Ok(()),
                Ok(Some(reason)) => Err(reason),
                Err(e) => Err(e.to_string()),
            },
        );
    }
}
