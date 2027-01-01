//! In-process commit object writes and unconditional `refs/aigit/` ref creation (`gix`).
use super::Inside;
use crate::git::Ident;
use gix::bstr::BString;
use gix::objs::Kind;
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::{FullName, Target};

pub(super) fn tidy(text: &str) -> bool {
    let edge = |c: char| c <= ' ' || ".,:;<>\"\\'".contains(c);
    !text.is_empty()
        && !text.starts_with(edge)
        && !text.ends_with(edge)
        && !text.contains(['<', '>', '\n', '\0'])
}

impl Inside {
    /// Whether the refs that keep a history are the usual ones: branches and
    /// HEAD, nothing of ours. That is so when nothing is set about it, and
    /// with what `git init` sets in a repository with a work tree.
    pub(super) fn usual_histories(&self) -> bool {
        self.config_opt("core.logAllRefUpdates")
            .is_some_and(|set| match set.last() {
                None => true,
                Some(val) => crate::git::parse_bool(val.as_deref()) == Some(true),
            })
    }

    /// A configured hook or a nonstandard hook directory needs Git.
    pub(super) fn no_hook(&self, name: &str) -> bool {
        if !self
            .config_opt("core.hooksPath")
            .is_some_and(|v| v.is_empty())
            || !self.config_entries("hook").is_some_and(|v| v.is_empty())
        {
            return false;
        }
        let hooks = self.raw().common_dir().join("hooks");
        crate::platform::git_hook_names(name).iter().all(|name| {
            matches!(
                std::fs::symlink_metadata(hooks.join(name)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
            )
        })
    }

    /// Configurations where writing or refreshing an index can run user
    /// code, select other entries or change its format are Git's to handle.
    pub(crate) fn ordinary_index_writes(&self) -> Option<()> {
        if !self.no_hook("post-index-change")
            || !self.config_entries("index")?.is_empty()
            || self.config_entries("core")?.iter().any(|(key, _)| {
                matches!(
                    key.as_str(),
                    "core.fsmonitor"
                        | "core.splitindex"
                        | "core.sparsecheckout"
                        | "core.ignorestat"
                        | "core.untrackedcache"
                )
            })
            || std::env::var_os("GIT_INDEX_VERSION").is_some()
        {
            return None;
        }
        Some(())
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
        Some(self.raw().write_object(&commit).ok()?.to_string())
    }

    /// Make the ref `name` of ours, pointing at the commit `new` (or point
    /// it there, wherever it was). `None`: not done here. No ref is moved
    /// from a known place here, and none is deleted: see `Git::update_ref`.
    pub(crate) fn create_ref(&self, name: &str, new: &str) -> Option<()> {
        if !name.starts_with("refs/aigit/")
            || !self.usual_histories()
            || !self.no_hook("reference-transaction")
        {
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
        self.raw().edit_references_as(Some(edit), None).ok()?;
        Some(())
    }
}
