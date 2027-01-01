//! Answers from a git library inside this process.
//!
//! Starting a git costs a few milliseconds on Linux and tens on Windows, and
//! one command asks dozens of small questions. The ones here are answered by
//! gitoxide, without starting anything. The git program stays the reference:
//! whatever the library is not sure of (a repository it does not open, an
//! error, a name that is not there, anything unusual) is `None` here, and the
//! caller starts a git for it as before. Checked-out loose branches use
//! the locked protocol in checkout_ref. Once a log was touched, a failure
//! is returned to the journal, never retried through Git. The caller owns
//! files and index installation. Index and object reads live in aigit-git.
mod checkout_ref;
mod config;
mod edit_tree;
mod history;
mod query;
mod write;

use crate::git::Located;
use crate::platform::printed_path;
use aigit_git::Repository;
use std::path::Path;

#[derive(Debug)]
pub(crate) struct Inside(Repository);

impl std::ops::Deref for Inside {
    type Target = Repository;

    fn deref(&self) -> &Repository {
        &self.0
    }
}

fn any_set(keys: &[&str]) -> bool {
    keys.iter().any(|k| std::env::var_os(k).is_some())
}

pub(crate) fn locate(start: &Path) -> Option<(Located, Inside)> {
    let (location, repo) = aigit_git::locate(start, printed_path)?;
    Some((location, Inside(repo)))
}

impl Inside {
    pub(crate) fn open(dir: &Path) -> Option<Self> {
        Repository::open(dir).map(Self)
    }
}
