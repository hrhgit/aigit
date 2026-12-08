//! Answers from a git library inside this process.
//!
//! Starting a git costs a few milliseconds on Linux and tens on Windows, and
//! one command asks dozens of small questions. The ones here are answered by
//! gitoxide, without starting anything. The git program stays the reference:
//! whatever the library is not sure of (a repository it does not open, an
//! error, a name that is not there, anything unusual) is `None` here, and the
//! caller starts a git for it as before. Files in the work tree and merges
//! are never touched from here; an index is only read, to store its tree
//! (`tree.rs`).
mod query;
mod tree;

use crate::git::{BRANCHES_ONLY, Ident, Located, Logged, is_id};
use crate::platform::printed_path;
use gix::bstr::{BString, ByteSlice};
use gix::objs::Kind;
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::{FullName, Target};
use std::collections::{BTreeMap, BTreeSet};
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

fn any_set(keys: &[&str]) -> bool {
    keys.iter().any(|k| std::env::var_os(k).is_some())
}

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

/// Where the repository around the directory `start` is: what
/// `git rev-parse --show-toplevel --absolute-git-dir --git-common-dir` says
/// there. `None`: git is asked (also when there is no repository).
pub(crate) fn locate(start: &Path) -> Option<(Located, Inside)> {
    use gix::discover::repository::Path as Found;
    use gix::discover::upwards::{Options, TrustPolicy};
    if any_set(&ODD_ENVIRONMENT) || any_set(&ODD_SEARCH) {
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
            Some(printed_path(&top)?)
        }
        None => None,
    };
    let at = Located {
        top,
        gitdir: printed_path(&gitdir)?,
        common: printed_path(&common)?,
    };
    Some((at, lib))
}

impl Inside {
    /// Open the git directory `dir` (the shared one, or a work tree's own).
    pub(crate) fn open(dir: &Path) -> Option<Inside> {
        if any_set(&ODD_ENVIRONMENT) {
            return None;
        }
        // Not the variables that point a git somewhere else (the work tree,
        // the index): `Git` takes those away from the gits it starts, too.
        let options = gix::open::Options::default()
            .clone_without_trust()
            .open_path_as_is(true)
            // A repository that belongs to someone else: git decides (safe.directory).
            .bail_if_untrusted(true)
            // What is recorded is what the objects say (see `Git::command`).
            .config_overrides(["core.useReplaceRefs=false"]);
        let mut repo = gix::open_opts(dir, options).ok()?;
        let set = |key: &str| repo.config_snapshot().string(key);
        let plain = repo.object_hash() == gix::hash::Kind::Sha1
            && set("extensions.refStorage").is_none_or(|kind| kind.eq_ignore_ascii_case(b"files"))
            // The work tree is not where the git directory says it is.
            && set("core.worktree").is_none()
            && !repo.common_dir().join("info").join("grafts").exists()
            && !repo.common_dir().join("shallow").exists();
        if !plain {
            return None;
        }
        repo.object_cache_size_if_unset(4 * 1024 * 1024);
        Some(Inside { repo })
    }

    /// The `kind` of object `name` leads to: `name` is an id, or a full ref name.
    fn find(&self, name: &str, kind: Kind) -> Option<gix::Object<'_>> {
        let id = if is_id(name) {
            gix::ObjectId::from_hex(name.as_bytes()).ok()?
        } else {
            self.fresh()?;
            let mut named = self.repo.try_find_reference(name).ok()??;
            if named.name().as_bstr() != name {
                return None; // found under another name by git's guessing rules
            }
            named.peel_to_id().ok()?.detach()
        };
        self.repo.try_find_object(id).ok()??.peel_to_kind(kind).ok()
    }

    /// `name^{commit}`: the id of the commit that `name` leads to.
    pub(crate) fn commit_id(&self, name: &str) -> Option<String> {
        Some(self.find(name, Kind::Commit)?.id.to_string())
    }

    /// `name^{tree}`: the id of the tree that `name` leads to.
    pub(crate) fn tree_id(&self, name: &str) -> Option<String> {
        Some(self.find(name, Kind::Tree)?.id.to_string())
    }

    /// The commit `name` leads to, as git stores it.
    pub(crate) fn commit_text(&self, name: &str) -> Option<String> {
        let found = self.find(name, Kind::Commit)?;
        Some(String::from_utf8_lossy(&found.data).into_owned())
    }

    /// The commit that the ref of exactly this name points at, itself.
    /// `None` also for a symbolic ref and for what is no commit: git says.
    pub(crate) fn ref_commit(&self, name: &str) -> Option<String> {
        self.fresh()?;
        let named = self.repo.try_find_reference(name).ok()??;
        if named.name().as_bstr() != name {
            return None; // found under another name by git's guessing rules
        }
        let id = named.target().try_id()?.to_owned();
        let header = self.repo.try_find_header(id).ok()??;
        (header.kind() == Kind::Commit).then(|| id.to_string())
    }

    /// Whether there is a ref of exactly this name. `None`: not known from
    /// here (and so when what is there goes by another name).
    pub(crate) fn has_ref(&self, name: &str) -> Option<bool> {
        self.fresh()?;
        match self.repo.try_find_reference(name).ok()? {
            None => Some(false),
            Some(named) => (named.name().as_bstr() == name).then_some(true),
        }
    }

    /// The id, if it is the full id of a commit.
    fn commit(&self, id: &str) -> Option<gix::ObjectId> {
        self.object(id, Kind::Commit)
    }

    /// The id, if it is the full id of an object of this kind.
    fn object(&self, id: &str, kind: Kind) -> Option<gix::ObjectId> {
        if !is_id(id) {
            return None;
        }
        let id = gix::ObjectId::from_hex(id.as_bytes()).ok()?;
        let header = self.repo.try_find_header(id).ok()??;
        (header.kind() == kind).then_some(id)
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
    /// whether it is a submodule pointer on either side and its change kind.
    pub(crate) fn changed(
        &self,
        a: &str,
        b: &str,
    ) -> Option<Vec<(Vec<u8>, bool, crate::git::DiffKind)>> {
        use crate::git::DiffKind;
        use gix::diff::tree::recorder::Change::*;
        let hash = self.repo.object_hash();
        let old = self.find(a, Kind::Tree)?;
        let new = self.find(b, Kind::Tree)?;
        let mut seen = gix::diff::tree::Recorder::default();
        gix::diff::tree(
            gix::objs::TreeRefIter::from_bytes(&old.data, hash),
            gix::objs::TreeRefIter::from_bytes(&new.data, hash),
            gix::diff::tree::State::default(),
            &self.repo.objects,
            &mut seen,
        )
        .ok()?;
        // Track `(link, present_in_a, present_in_b)` per non-tree path so
        // directory/file replacements and mode changes classify identically
        // to `git diff-tree -r --raw --no-renames`.
        let mut files: BTreeMap<Vec<u8>, (bool, bool, bool)> = BTreeMap::new();
        for change in seen.records {
            let (path, old_mode, new_mode) = match change {
                Addition {
                    entry_mode, path, ..
                } => (path, None, Some(entry_mode)),
                Deletion {
                    entry_mode, path, ..
                } => (path, Some(entry_mode), None),
                Modification {
                    previous_entry_mode,
                    entry_mode,
                    path,
                    ..
                } => (path, Some(previous_entry_mode), Some(entry_mode)),
            };
            let old_file = old_mode.filter(|m| !m.is_tree());
            let new_file = new_mode.filter(|m| !m.is_tree());
            if old_file.is_none() && new_file.is_none() {
                continue;
            }
            let link =
                old_file.is_some_and(|m| m.is_commit()) || new_file.is_some_and(|m| m.is_commit());
            let entry = files.entry(path.into()).or_insert((false, false, false));
            entry.0 |= link;
            entry.1 |= old_file.is_some();
            entry.2 |= new_file.is_some();
        }
        let classify = |(path, (link, in_a, in_b))| {
            let kind = match (in_a, in_b) {
                (false, true) => DiffKind::Added,
                (true, false) => DiffKind::Deleted,
                _ => DiffKind::Modified,
            };
            (path, link, kind)
        };
        Some(files.into_iter().map(classify).collect())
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
            let mut author = Ident::default();
            for line in head.lines() {
                if line.starts_with(b"encoding ") {
                    return None; // git turns the message into UTF-8
                }
                if parent.is_none()
                    && let Some(id) = line.strip_prefix(b"parent ")
                {
                    parent = Some(gix::ObjectId::from_hex(id).ok()?);
                } else if let Some(v) = line.strip_prefix(b"author ") {
                    let v = String::from_utf8_lossy(v);
                    if let (Some(lt), Some(gt)) = (v.find(" <"), v.rfind('>')) {
                        author.name = v[..lt].to_string();
                        author.email = v[lt + 2..gt].to_string();
                    }
                }
            }
            commits.push(Logged {
                id: at.to_string(),
                parent: parent.map(|id| id.to_string()),
                author,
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

    /// Which of `paths` exist as non-tree entries in the tree of `rev`.
    pub(crate) fn tree_contains(&self, rev: &str, paths: &[&str]) -> Option<BTreeSet<String>> {
        let tree_obj = self.find(rev, Kind::Tree)?;
        let tree = tree_obj.into_tree();
        let mut found = BTreeSet::new();
        for &path in paths {
            if let Some(entry) = tree.lookup_entry_by_path(path).ok()?
                && !entry.mode().is_tree()
            {
                found.insert(path.to_string());
            }
        }
        Some(found)
    }

    /// Every key-value entry in sections named `name` (with any subsection),
    /// canonicalized to match `git config --null --get-regexp`: lowercase
    /// section and variable names, case-preserving subsection, normalized
    /// values, in config-read order. `None` when config depends on the work
    /// tree or a section has an implicit (valueless) key.
    pub(crate) fn config_entries(&self, name: &str) -> Option<Vec<(String, Option<String>)>> {
        if !self.one_configuration() {
            return None;
        }
        let config = self.repo.config_snapshot();
        let mut entries = vec![];
        if let Some(sections) = config.plumbing().sections_by_name_and_filter(name, of_git) {
            for section in sections {
                let mut prefix = section.header().name().to_str().ok()?.to_ascii_lowercase();
                prefix.push('.');
                if let Some(sub) = section.header().subsection_name() {
                    prefix.push_str(&sub.to_str_lossy());
                    prefix.push('.');
                }
                let expected = section.body().num_values();
                let mut seen = 0;
                for (key, value) in section.body() {
                    seen += 1;
                    let val =
                        if value.is_empty() && section.body().value_implicit(&key) == Some(None) {
                            None
                        } else {
                            Some(value.to_str_lossy().into_owned())
                        };
                    let full_key = format!("{prefix}{}", key.to_ascii_lowercase());
                    entries.push((full_key, val));
                }
                if seen != expected {
                    return None;
                }
            }
        }
        Some(entries)
    }

    /// Config entries that govern `git merge-tree` results (`merge.*`,
    /// `diff.renames`, `diff.renameLimit`, `diff.algorithm`, `core.autocrlf`,
    /// `core.eol`, `core.attributesFile`), matching `git config --null --get-regexp`.
    pub(crate) fn merge_rule_config(&self) -> Option<Vec<(String, Option<String>)>> {
        let mut entries = self.config_entries("merge")?;
        for (k, v) in self.config_entries("diff")? {
            if matches!(
                k.as_str(),
                "diff.renames" | "diff.renamelimit" | "diff.algorithm"
            ) {
                entries.push((k, v));
            }
        }
        for (k, v) in self.config_entries("core")? {
            if matches!(
                k.as_str(),
                "core.autocrlf" | "core.eol" | "core.attributesfile"
            ) {
                entries.push((k, v));
            }
        }
        Some(entries)
    }

    /// Whether the repository has no work tree of its own (`core.bare`).
    /// `None`: not known from here.
    pub(crate) fn bare(&self) -> Option<bool> {
        if !self.one_configuration() {
            return None;
        }
        self.repo.config_snapshot().boolean("core.bare")
    }

    /// The list of packed refs as it is on disk now: it is read again every
    /// time. The library would keep the one it has for as long as the file's
    /// time stamp stays the same, and two changes can fall on one time stamp.
    /// When `packed-refs` has been deleted since it was cached, refresh via
    /// `cached_packed_buffer` so the stale buffer is dropped.
    fn fresh(&self) -> Option<()> {
        if self.repo.refs.packed_refs_path().exists() {
            self.repo.refs.force_refresh_packed_buffer().ok()?;
        } else {
            self.repo.refs.cached_packed_buffer().ok()?;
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
    /// A hook that says it only looks at branches (`git::BRANCHES_ONLY`)
    /// does nothing for a ref of ours: as good as none.
    fn no_hook(&self) -> bool {
        let hooks = self.repo.common_dir().join("hooks");
        let none = |name: &str| match std::fs::read(hooks.join(name)) {
            Ok(bytes) => bytes
                .lines()
                .any(|line| line.trim_end() == BRANCHES_ONLY.as_bytes()),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        };
        // Hooks kept somewhere else are not looked for: git moves the refs.
        self.config("core.hooksPath")
            .is_some_and(|set| set.is_empty())
            && crate::platform::git_hook_names("reference-transaction")
                .iter()
                .all(|name| none(name))
    }

    /// The commit HEAD is at and the full name of the branch it is on
    /// (`None` when it is on no branch). For a work tree's own git directory.
    pub(crate) fn head(&self) -> Option<(String, Option<String>)> {
        self.fresh()?;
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
        let signature = gix::actor::Signature {
            name: who.name.as_str().into(),
            email: who.email.as_str().into(),
            time: gix::date::Time {
                seconds: time,
                offset: 0,
            },
        };
        let mut commit = gix::objs::Commit {
            tree: self.object(tree, Kind::Tree)?,
            parents: Default::default(),
            author: signature.clone(),
            committer: signature,
            encoding: None,
            message: message.into(),
            extra_headers: vec![],
        };
        for parent in parents {
            commit.parents.push(self.commit(parent)?);
        }
        Some(self.repo.write_object(&commit).ok()?.to_string())
    }

    /// Make the ref `name` of ours, pointing at the commit `new` (or point
    /// it there, wherever it was). `None`: not done here. No ref is moved
    /// from a known place here, and none is deleted: see `Git::update_ref`.
    pub(crate) fn create_ref(&self, name: &str, new: &str) -> Option<()> {
        if !name.starts_with("refs/aigit/") || !self.usual_histories() || !self.no_hook() {
            return None;
        }
        self.fresh()?;
        let edit = RefEdit {
            change: Change::Update {
                log: LogChange {
                    mode: RefLog::AndReference,
                    force_create_reflog: false,
                    message: BString::default(),
                },
                expected: PreviousValue::Any,
                new: Target::Object(self.commit(new)?),
            },
            name: FullName::try_from(name).ok()?,
            deref: false,
        };
        // No committer: under `usual_histories` git keeps no log for a ref
        // of ours, so none is asked for (working one out reads the time zone
        // files). A ref that has a log all the same fails here, and git moves it.
        self.repo.edit_references_as(Some(edit), None).ok()?;
        Some(())
    }
}
