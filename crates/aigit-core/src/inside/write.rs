//! In-process commit object writes and unconditional `refs/aigit/` ref creation (`gix`).
use super::Inside;
use crate::git::Ident;
use gix::bstr::BString;
use gix::objs::Kind;
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::{FullName, Target};

impl Inside {
    /// Whether the refs that keep a history are the usual ones: branches and
    /// HEAD, nothing of ours. That is so when nothing is set about it, and
    /// with what `git init` sets in a repository with a work tree.
    fn usual_histories(&self) -> bool {
        self.config_opt("core.logAllRefUpdates")
            .is_some_and(|set| match set.last() {
                None => true,
                Some(val) => crate::git::parse_bool(val.as_deref()) == Some(true),
            })
    }

    /// Whether git would run nothing of the repository's own when a ref
    /// moves. It runs the `reference-transaction` hook; the library does not.
    /// Reads `aigit.mainHookChained` directly without scanning hook script
    /// bodies; older installs without that key fall back to
    /// `store::compat::legacy_ref_hook_skippable`.
    fn no_hook(&self) -> bool {
        // Hooks kept somewhere else are not looked for: git moves the refs.
        if !self
            .config("core.hooksPath")
            .is_some_and(|set| set.is_empty())
        {
            return false;
        }
        let Some(chained) = self.config(crate::git::MAIN_HOOK_CHAINED) else {
            return false;
        };
        if let Some(last) = chained.last() {
            return !crate::git::hook_is_chained(last, "reference-transaction");
        }
        let hooks = self.repo.common_dir().join("hooks");
        crate::platform::git_hook_names("reference-transaction")
            .iter()
            .all(|name| crate::store::compat::legacy_ref_hook_skippable(&hooks.join(name)))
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
