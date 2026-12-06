//! Answers from a git library inside this process.
//!
//! Starting a git costs a few milliseconds on Linux and tens on Windows, and
//! one command asks dozens of small questions. The ones here are answered by
//! gitoxide, without starting anything. The git program stays the reference:
//! whatever the library is not sure of (a repository it does not open, an
//! error, a name that is not there, anything unusual) is `None` here, and the
//! caller starts a git for it as before. Files in the work tree, the index
//! and merges are never touched from here.
use crate::git::{Ident, Logged, is_id};
use gix::bstr::{BString, ByteSlice};
use gix::objs::Kind;
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::{FullName, Target};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug)]
pub(crate) struct Inside {
    repo: gix::Repository,
}

/// Things in the environment that change what git reads, which the library
/// does not follow in the same way. With any of them set, git is asked.
const ODD_ENVIRONMENT: [&str; 9] = [
    "AIGIT_NO_LIB", // tests: everything must also work with the library off
    "GIT_NAMESPACE",
    "GIT_SHALLOW_FILE",
    "GIT_GRAFT_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_REPLACE_REF_BASE",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG",
];

impl Inside {
    /// Open the git directory `dir` (the shared one, or a work tree's own).
    pub(crate) fn open(dir: &Path) -> Option<Inside> {
        if ODD_ENVIRONMENT
            .iter()
            .any(|k| std::env::var_os(k).is_some())
        {
            return None;
        }
        // Not the variables that point a git somewhere else (the work tree,
        // the index): `Git` takes those away from the gits it starts, too.
        let options = gix::open::Options::default()
            .clone_without_trust()
            .open_path_as_is(true)
            // A repository that belongs to someone else: git decides (safe.directory).
            .bail_if_untrusted(true)
            // What is recorded is what the objects say (see `Git::command_in`).
            .config_overrides(["core.useReplaceRefs=false"]);
        let mut repo = gix::open_opts(dir, options).ok()?;
        let plain = repo.object_hash() == gix::hash::Kind::Sha1
            && repo
                .config_snapshot()
                .string("extensions.refStorage")
                .is_none_or(|kind| kind.eq_ignore_ascii_case(b"files"))
            && !repo.common_dir().join("info").join("grafts").exists();
        if !plain {
            return None;
        }
        repo.object_cache_size_if_unset(4 * 1024 * 1024);
        Some(Inside { repo })
    }

    /// The object `name` means: an id, or a full ref name.
    fn find(&self, name: &str) -> Option<gix::Object<'_>> {
        let id = if is_id(name) {
            gix::ObjectId::from_hex(name.as_bytes()).ok()?
        } else {
            // The list of packed refs is read again every time. The library
            // would keep the one it has for as long as the file's time stamp
            // stays the same, and two changes can fall on one time stamp.
            if self.repo.refs.packed_refs_path().exists() {
                self.repo.refs.force_refresh_packed_buffer().ok()?;
            }
            let mut named = self.repo.try_find_reference(name).ok()??;
            if named.name().as_bstr() != name {
                return None; // found under another name by git's guessing rules
            }
            named.peel_to_id().ok()?.detach()
        };
        self.repo.try_find_object(id).ok()?
    }

    /// `name^{commit}`: the id of the commit that `name` leads to.
    pub(crate) fn commit_id(&self, name: &str) -> Option<String> {
        let found = self.find(name)?.peel_to_kind(Kind::Commit).ok()?;
        Some(found.id.to_string())
    }

    /// `name^{tree}`: the id of the tree that `name` leads to.
    pub(crate) fn tree_id(&self, name: &str) -> Option<String> {
        let found = self.find(name)?.peel_to_kind(Kind::Tree).ok()?;
        Some(found.id.to_string())
    }

    /// The commit `name` leads to, as git stores it.
    pub(crate) fn commit_text(&self, name: &str) -> Option<String> {
        let found = self.find(name)?.peel_to_kind(Kind::Commit).ok()?;
        Some(String::from_utf8_lossy(&found.data).into_owned())
    }

    /// The id, if it is the full id of a commit.
    fn commit(&self, id: &str) -> Option<gix::ObjectId> {
        if !is_id(id) {
            return None;
        }
        let id = gix::ObjectId::from_hex(id.as_bytes()).ok()?;
        let header = self.repo.try_find_header(id).ok()??;
        (header.kind() == Kind::Commit).then_some(id)
    }

    pub(crate) fn is_ancestor(&self, ancestor: &str, of: &str) -> Option<bool> {
        let (ancestor, of) = (self.commit(ancestor)?, self.commit(of)?);
        self.repo.is_ancestor(ancestor, of).ok()
    }

    /// `Some(None)`: the two have no history in common.
    pub(crate) fn merge_base(&self, a: &str, b: &str) -> Option<Option<String>> {
        let (a, b) = (self.commit(a)?, self.commit(b)?);
        let base = self.repo.merge_base(a, b).ok()?;
        Some(base.map(|id| id.to_string()))
    }

    /// The files that differ between two trees, in path order, each with
    /// whether it is a submodule pointer on either side.
    pub(crate) fn changed(&self, a: &str, b: &str) -> Option<Vec<(Vec<u8>, bool)>> {
        use gix::diff::tree::recorder::Change::*;
        let hash = self.repo.object_hash();
        let old = self.find(a)?.peel_to_kind(Kind::Tree).ok()?;
        let new = self.find(b)?.peel_to_kind(Kind::Tree).ok()?;
        let mut seen = gix::diff::tree::Recorder::default();
        gix::diff::tree(
            gix::objs::TreeRefIter::from_bytes(&old.data, hash),
            gix::objs::TreeRefIter::from_bytes(&new.data, hash),
            gix::diff::tree::State::default(),
            &self.repo.objects,
            &mut seen,
        )
        .ok()?;
        let mut files: BTreeMap<Vec<u8>, bool> = BTreeMap::new();
        for change in seen.records {
            let (path, modes) = match change {
                Addition {
                    entry_mode, path, ..
                }
                | Deletion {
                    entry_mode, path, ..
                } => (path, [Some(entry_mode), None]),
                Modification {
                    previous_entry_mode,
                    entry_mode,
                    path,
                    ..
                } => (path, [Some(previous_entry_mode), Some(entry_mode)]),
            };
            // Directories are not listed, only what is in them.
            let mut sides = modes.into_iter().flatten().filter(|mode| !mode.is_tree());
            let Some(first) = sides.next() else {
                continue;
            };
            let link = first.is_commit() || sides.any(|mode| mode.is_commit());
            *files.entry(path.into()).or_default() |= link;
        }
        Some(files.into_iter().collect())
    }

    /// The commits on the first-parent line after `from` (or from the very
    /// first one) up to `to`, oldest first. `None` when `from` is not on
    /// that line: what git lists then depends on more than this line.
    pub(crate) fn log_first_parent(&self, from: Option<&str>, to: &str) -> Option<Vec<Logged>> {
        let from = match from {
            Some(from) => Some(self.commit(from)?),
            None => None,
        };
        let mut at = self.commit(to)?;
        let mut commits = vec![];
        while Some(at) != from {
            let commit = self.repo.find_commit(at).ok()?;
            let text = commit.data.as_bstr();
            let (head, message) = match text.find("\n\n") {
                Some(end) => (&text[..end], &text[end + 2..]),
                None => (text, &text[text.len()..]),
            };
            if message.contains(&0) {
                return None; // git cuts the message there
            }
            let mut parent = None;
            for line in head.lines() {
                if line.starts_with(b"encoding ") {
                    return None; // git turns the message into UTF-8
                }
                if parent.is_none()
                    && let Some(id) = line.strip_prefix(b"parent ")
                {
                    parent = Some(gix::ObjectId::from_hex(id).ok()?);
                }
            }
            commits.push(Logged {
                id: at.to_string(),
                parent: parent.map(|id| id.to_string()),
                message: String::from_utf8_lossy(message).into_owned(),
            });
            match parent {
                Some(parent) => at = parent,
                None if from.is_some() => return None,
                None => break,
            }
        }
        commits.reverse();
        Some(commits)
    }

    /// Every value set for `key`, in the order git reads them (the last one
    /// counts). `None`: work trees here have configuration of their own.
    pub(crate) fn config(&self, key: &str) -> Option<Vec<String>> {
        let config = self.repo.config_snapshot();
        if config.boolean("extensions.worktreeConfig") == Some(true) {
            return None;
        }
        let found = config.plumbing().strings(key).unwrap_or_default();
        Some(
            found
                .into_iter()
                .map(|value| value.to_str_lossy().into_owned())
                .collect(),
        )
    }

    /// The commit HEAD is at and the full name of the branch it is on
    /// (`None` when it is on no branch). For a work tree's own git directory.
    pub(crate) fn head(&self) -> Option<(String, Option<String>)> {
        let mut head = self.repo.head().ok()?;
        let branch = head.referent_name().map(|name| name.as_bstr().to_string());
        let commit = head.peel_to_commit().ok()?;
        Some((commit.id.to_string(), branch))
    }

    /// A commit object, written as `git commit-tree` writes it.
    pub(crate) fn commit_tree(
        &self,
        tree: &str,
        parents: &[&str],
        message: &str,
        who: &Ident,
        time: i64,
    ) -> Option<String> {
        // git tidies names and refuses some messages; those are left to it.
        let tidy = |text: &str| {
            let edge = |c: char| c <= ' ' || ".,:;<>\"\\'".contains(c);
            !text.is_empty()
                && !text.starts_with(edge)
                && !text.ends_with(edge)
                && !text.contains(['<', '>', '\n', '\0'])
        };
        if !tidy(&who.name) || !tidy(&who.email) || message.contains('\0') || message.is_empty() {
            return None;
        }
        if !self.config("i18n.commitEncoding")?.is_empty() {
            return None;
        }
        let id = |text: &str, kind: Kind| {
            if !is_id(text) {
                return None;
            }
            let id = gix::ObjectId::from_hex(text.as_bytes()).ok()?;
            let header = self.repo.try_find_header(id).ok()??;
            (header.kind() == kind).then_some(id)
        };
        let signature = gix::actor::Signature {
            name: who.name.as_str().into(),
            email: who.email.as_str().into(),
            time: gix::date::Time {
                seconds: time,
                offset: 0,
            },
        };
        let mut commit = gix::objs::Commit {
            tree: id(tree, Kind::Tree)?,
            parents: Default::default(),
            author: signature.clone(),
            committer: signature,
            encoding: None,
            message: message.into(),
            extra_headers: vec![],
        };
        for parent in parents {
            commit.parents.push(id(parent, Kind::Commit)?);
        }
        Some(self.repo.write_object(&commit).ok()?.to_string())
    }

    /// Point the ref `name` at the commit `new`; with `old`, only from there.
    /// `None`: not done here (also when it is somewhere else than `old`).
    pub(crate) fn update_ref(&self, name: &str, new: &str, old: Option<&str>) -> Option<()> {
        if !self.movable(name) {
            return None;
        }
        let expected = match old {
            Some(old) => PreviousValue::MustExistAndMatch(Target::Object(self.commit(old)?)),
            None => PreviousValue::Any,
        };
        let edit = RefEdit {
            change: Change::Update {
                log: LogChange {
                    mode: RefLog::AndReference,
                    force_create_reflog: false,
                    message: BString::default(),
                },
                expected,
                new: Target::Object(self.commit(new)?),
            },
            name: FullName::try_from(name).ok()?,
            deref: false,
        };
        self.repo.edit_reference(edit).ok().map(|_| ())
    }

    pub(crate) fn delete_ref(&self, name: &str) -> Option<()> {
        if !self.movable(name) {
            return None;
        }
        let edit = RefEdit {
            change: Change::Delete {
                expected: PreviousValue::Any,
                log: RefLog::AndReference,
            },
            name: FullName::try_from(name).ok()?,
            deref: false,
        };
        self.repo.edit_reference(edit).ok().map(|_| ())
    }

    /// Whether `name` can be moved from here: a ref of ours, or a branch
    /// that the HEAD next to it is not on. Moving the branch HEAD is on also
    /// adds a line to the history of HEAD, which is left to git.
    fn movable(&self, name: &str) -> bool {
        if name.starts_with("refs/aigit/") {
            return true;
        }
        let Ok(head) = self.repo.head() else {
            return false;
        };
        name.starts_with("refs/heads/")
            && head.referent_name().is_none_or(|on| on.as_bstr() != name)
            // The history of a branch names who moved it.
            && self.repo.committer().is_some_and(|who| who.is_ok())
    }
}
