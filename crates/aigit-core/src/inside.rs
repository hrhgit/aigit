//! Answers from a git library inside this process.
//!
//! Starting a git costs a few milliseconds on Linux and tens on Windows, and
//! one command asks dozens of small questions. The ones here are answered by
//! gitoxide, without starting anything. The git program stays the reference:
//! whatever the library is not sure of (a repository it does not open, an
//! error, a name that is not there, anything unusual) is `None` here, and the
//! caller starts a git for it as before. Files in the work tree, the index
//! and merges are never touched from here.
use crate::git::{Ident, Located, Logged, is_id};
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

/// More of them, which change where git looks for a repository.
const ODD_SEARCH: [&str; 2] = ["GIT_CEILING_DIRECTORIES", "GIT_DISCOVERY_ACROSS_FILESYSTEM"];

/// Whether the library and git take this machine's time zone for the same
/// one. It goes into every line of the history kept of a ref. On Windows
/// they need not: git asks Windows; the library reads `TZ` in its own way
/// (a place name there means nothing to git), and without it looks the zone
/// up in a table that was put into this program when it was built.
const ZONE_AS_GIT: bool = !cfg!(windows);

/// Whether git reads the section too: it is from one of git's own files, or
/// from what the environment adds to them (`GIT_CONFIG_COUNT`). The library
/// keeps more in the same place: settings of its own, made from other
/// variables, and the one it is given here when a repository is opened.
fn of_git(section: &gix::config::file::Metadata) -> bool {
    use gix::config::Source::*;
    matches!(
        section.source,
        GitInstallation | System | Git | User | Local | Worktree | Env
    )
}

/// A path as git prints it.
fn printed(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if !cfg!(windows) {
        return Some(text.to_string());
    }
    // What Windows calls `\\?\C:\a\b` is `C:/a/b` to git, and
    // `\\?\UNC\host\share` is `//host/share`.
    let text = match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(text).to_string(),
    };
    Some(text.replace('\\', "/"))
}

/// Where the repository around the directory `start` is: what
/// `git rev-parse --show-toplevel --absolute-git-dir --git-common-dir` says
/// there. `None`: git is asked (also when there is no repository).
pub(crate) fn locate(start: &Path) -> Option<Located> {
    use gix::discover::repository::Path as Found;
    use gix::discover::upwards::{Options, TrustPolicy};
    let mut odd = ODD_ENVIRONMENT.iter().chain(&ODD_SEARCH);
    if odd.any(|k| std::env::var_os(k).is_some()) {
        return None;
    }
    let start = std::fs::canonicalize(start).ok()?;
    if !start.is_dir() {
        return None;
    }
    let options = Options {
        // Something on the way belongs to someone else: git decides (safe.directory).
        trust: TrustPolicy::Required(gix::sec::Trust::Full),
        ..Default::default()
    };
    let (found, _) = gix::discover::upwards_opts(&start, options).ok()?;
    let (top, gitdir, linked) = match found {
        Found::WorkTree(top) => {
            let gitdir = top.join(".git");
            (Some(top), gitdir, false)
        }
        Found::LinkedWorkTree { work_dir, git_dir } => (Some(work_dir), git_dir, true),
        Found::Repository(dir) => (None, dir, false),
    };
    let gitdir = std::fs::canonicalize(gitdir).ok()?;
    let common = match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(text) => {
            let text = text.trim_end_matches(['\n', '\r']);
            std::fs::canonicalize(gitdir.join(text)).ok()?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !linked => gitdir.clone(),
        Err(_) => return None, // a submodule, or something that cannot be read
    };
    let lib = Inside::open(&common)?;
    let bare = lib.bare()?;
    let top = match top {
        // Inside a git directory there is no work tree to speak of.
        Some(_) if start.starts_with(&gitdir) || start.starts_with(&common) => None,
        Some(top) => {
            let top = std::fs::canonicalize(top).ok()?;
            if !start.starts_with(&top) || (bare && !linked) {
                return None;
            }
            // A `.git` on the way up that is not this repository's: git may
            // stop at it with an error.
            let mut dir = start.as_path();
            while dir != top {
                if dir.join(".git").symlink_metadata().is_ok() {
                    return None;
                }
                dir = dir.parent()?;
            }
            Some(printed(&top)?)
        }
        None => None,
    };
    Some(Located {
        top,
        gitdir: printed(&gitdir)?,
        common: printed(&common)?,
    })
}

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
        let set = |key: &str| repo.config_snapshot().string(key);
        let plain = repo.object_hash() == gix::hash::Kind::Sha1
            && set("extensions.refStorage").is_none_or(|kind| kind.eq_ignore_ascii_case(b"files"))
            // The work tree is not where the git directory says it is.
            && set("core.worktree").is_none()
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

    /// Whether configuration reads the same in every work tree. It does not
    /// where work trees have settings of their own, nor where a file is
    /// taken in on a condition (`includeIf`): git looks at the work tree it
    /// runs in and at the branch that is on there, each time it is asked.
    /// What was read here, once, is then not what git reads.
    fn one_configuration(&self) -> bool {
        let config = self.repo.config_snapshot();
        let on_condition = config.plumbing().sections_by_name("includeIf");
        config.boolean("extensions.worktreeConfig") != Some(true)
            && on_condition.is_none_or(|mut sections| sections.next().is_none())
    }

    /// Every value set for `key`, in the order git reads them (the last one
    /// counts). `None`: what is set depends on where it is asked.
    pub(crate) fn config(&self, key: &str) -> Option<Vec<String>> {
        if !self.one_configuration() {
            return None;
        }
        let config = self.repo.config_snapshot();
        let found = config.plumbing().strings_filter(key, of_git);
        Some(
            found
                .unwrap_or_default()
                .into_iter()
                .map(|value| value.to_str_lossy().into_owned())
                .collect(),
        )
    }

    /// Whether the repository has no work tree of its own (`core.bare`).
    /// `None`: not known from here.
    pub(crate) fn bare(&self) -> Option<bool> {
        if !self.one_configuration() {
            return None;
        }
        self.repo.config_snapshot().boolean("core.bare")
    }

    /// The list of packed refs as it is on disk now (see `find`).
    fn fresh(&self) -> Option<()> {
        if self.repo.refs.packed_refs_path().exists() {
            self.repo.refs.force_refresh_packed_buffer().ok()?;
        }
        Some(())
    }

    /// Whether the refs that keep a history are the usual ones: branches and
    /// HEAD, nothing of ours. That is so when nothing is set about it, and
    /// with what `git init` sets in a repository with a work tree.
    fn usual_histories(&self) -> bool {
        let yes =
            |value: &String| ["true", "yes", "on", "1"].contains(&value.to_lowercase().as_str());
        self.config("core.logAllRefUpdates")
            .is_some_and(|set| set.last().is_none_or(yes))
    }

    /// Whether git would run nothing of the repository's own when a ref
    /// moves. It runs the `reference-transaction` hook; the library does not.
    fn no_hook(&self) -> bool {
        let hooks = self.repo.common_dir().join("hooks");
        let there = |name: &str| hooks.join(name).symlink_metadata().is_ok();
        // Hooks kept somewhere else are not looked for: git moves the refs.
        self.config("core.hooksPath")
            .is_some_and(|set| set.is_empty())
            && !there("reference-transaction")
            && !there("reference-transaction.exe")
    }

    /// Whether the history kept of a branch or of HEAD is written from here
    /// as git writes it: who moves it is known, the time zone is the one
    /// git would write, and the repository is of the usual kind (the
    /// library and git decide differently in others whether there is such a
    /// history at all).
    fn keeps_history_as_git(&self) -> bool {
        ZONE_AS_GIT
            && self.repo.committer().is_some_and(|who| who.is_ok())
            && self.bare() == Some(false)
    }

    /// Move the HEAD of this work tree from the commit `from` to `to`: the
    /// branch it is on when that is `branch`, HEAD itself when it is on
    /// none. Both keep a line about it with `note`, as with
    /// `git update-ref -m`. `None`: not done here.
    pub(crate) fn move_head(
        &self,
        branch: Option<&str>,
        to: &str,
        from: &str,
        note: &str,
    ) -> Option<()> {
        self.fresh()?;
        let head = self.repo.head().ok()?;
        let on = head.referent_name().map(|name| name.as_bstr().to_string());
        let plain = |c: char| c == ' ' || c.is_ascii_graphic();
        if on.as_deref() != branch
            || !self.keeps_history_as_git()
            || !self.usual_histories()
            || !self.no_hook()
            || note.is_empty()
            || !note.chars().all(plain)
            || note.starts_with(' ')
            || note.ends_with(' ')
        {
            return None;
        }
        let edit = RefEdit {
            change: Change::Update {
                log: LogChange {
                    mode: RefLog::AndReference,
                    force_create_reflog: false,
                    message: note.into(),
                },
                expected: PreviousValue::MustExistAndMatch(Target::Object(self.commit(from)?)),
                new: Target::Object(self.commit(to)?),
            },
            name: FullName::try_from("HEAD").ok()?,
            // On a branch, the branch moves and HEAD keeps pointing at it.
            deref: branch.is_some(),
        };
        self.repo.edit_reference(edit).ok().map(|_| ())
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
        self.fresh()?;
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
        self.fresh()?;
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
        if !self.usual_histories() || !self.no_hook() {
            return false;
        }
        if name.starts_with("refs/aigit/") {
            return true;
        }
        let Ok(head) = self.repo.head() else {
            return false;
        };
        name.starts_with("refs/heads/")
            && head.referent_name().is_none_or(|on| on.as_bstr() != name)
            && self.keeps_history_as_git()
    }
}
