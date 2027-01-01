//! Moving a checked-out loose branch. Never compare against a value from
//! packed-refs cached before acquiring the branch lock. Never write that file.
use super::{Inside, write::tidy};
use crate::git::{Git, Ident, RefUpdate};
use gix::lock::{self, acquire::Fail};
use gix::refs::{FullName, log::Line};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

fn existing_log(path: &Path) -> Option<File> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    File::options().append(true).open(path).ok()
}

impl Inside {
    fn checkout_log(&self, git: &Git, old: &str, new: &str, message: &str) -> Option<Vec<u8>> {
        if !self.usual_histories()
            || !self.no_hook("reference-transaction")
            || super::any_set(&[
                "GIT_COMMITTER_NAME",
                "GIT_COMMITTER_EMAIL",
                "GIT_COMMITTER_DATE",
                "TZ",
            ])
            || !self.config_entries("committer")?.is_empty()
            || self.config_entries("core")?.iter().any(|(key, _)| {
                matches!(
                    key.as_str(),
                    "core.sharedrepository"
                        | "core.fsync"
                        | "core.fsyncmethod"
                        | "core.prefersymlinkrefs"
                        | "core.filesreflocktimeout"
                )
            })
            || message.is_empty()
            || message
                .split_ascii_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                != message
        {
            return None;
        }
        let name = self.config("user.name")?.pop();
        let email = self.config("user.email")?.pop();
        let who = match (name, email) {
            (Some(name), Some(email)) => Ident { name, email },
            (name, email) if self.config_opt("user.useConfigOnly")?.is_empty() => {
                git.implicit_committer(name, email)?
            }
            _ => return None,
        };
        if !tidy(&who.name) || !tidy(&who.email) {
            return None;
        }
        let line = Line {
            previous_oid: self.commit(old)?,
            new_oid: self.commit(new)?,
            signature: gix::actor::Signature {
                name: who.name.into(),
                email: who.email.into(),
                time: gix::date::Time::now_local()?,
            },
            message: message.into(),
        };
        let mut bytes = Vec::new();
        line.write_to(&mut bytes).ok()?;
        Some(bytes)
    }

    /// None only before either log or the branch has been changed. Losing
    /// HEAD to another branch at the same commit is still a race.
    pub(crate) fn advance_checkout_branch(
        &self,
        git: &Git,
        name: &str,
        new: &str,
        old: &str,
        message: &str,
    ) -> Option<io::Result<RefUpdate>> {
        let gitdir = git.gitdir.as_deref()?;
        let common = self.raw().common_dir();
        if !name.starts_with("refs/heads/")
            || old == new
            || !gitdir.starts_with(common.join("worktrees"))
            || !name.is_ascii()
            || name.contains('\\')
        {
            return None;
        }
        FullName::try_from(name).ok()?;
        let head = gitdir.join("HEAD");
        let branch = common.join(name);
        if !head.symlink_metadata().ok()?.is_file() || !branch.symlink_metadata().ok()?.is_file() {
            return None;
        }
        let line = self.checkout_log(git, old, new, message)?;
        crate::platform::test_pause("before_checkout_ref");
        // Losing a lock is not an invitation to update the old branch by
        // name. HEAD may now point elsewhere, even at the same commit.
        let _head = match lock::Marker::acquire_to_hold_resource(
            &head,
            Fail::Immediately,
            None,
            Default::default(),
        ) {
            Ok(held) => held,
            Err(e) => {
                return Some(Ok(RefUpdate::LockBusy {
                    detail: e.to_string(),
                }));
            }
        };
        let mut reference = match lock::File::acquire_to_update_resource(
            &branch,
            Fail::Immediately,
            None,
            Default::default(),
        ) {
            Ok(held) => held,
            Err(e) => {
                return Some(Ok(RefUpdate::LockBusy {
                    detail: e.to_string(),
                }));
            }
        };
        let actual = match fs::read(&head) {
            Ok(current) => current,
            Err(e) => {
                return Some(Ok(RefUpdate::LockBusy {
                    detail: e.to_string(),
                }));
            }
        };
        if actual != format!("ref: {name}\n").as_bytes() {
            return Some(Ok(RefUpdate::Raced {
                now: self.loose_ref_id(name).map(|id| id.to_string()),
            }));
        }
        // A simultaneous pack can have removed the loose file. Git then
        // resolves the current packed value itself, under its own lock.
        let current = self.loose_ref_id(name)?.to_string();
        if current != old {
            return Some(Ok(if current == new {
                RefUpdate::AlreadyThere
            } else {
                RefUpdate::Raced { now: Some(current) }
            }));
        }
        let mut shared = existing_log(&common.join("logs").join(name))?;
        let mut local = existing_log(&gitdir.join("logs/HEAD"))?;
        writeln!(reference, "{new}").ok()?;
        let ready = reference.close().ok()?;
        // Keep both locks until commit. From the first append, an error
        // requires the normal read-back verdict, never another update-ref.
        Some((|| {
            shared.write_all(&line)?;
            if std::env::var("AIGIT_TEST_ERRORPOINT")
                .is_ok_and(|p| p == "checkout_after_branch_log")
            {
                return Err(io::Error::other("test HEAD log write failed"));
            }
            local.write_all(&line)?;
            ready.commit().map_err(|e| e.error)?;
            Ok(RefUpdate::Moved)
        })())
    }
}
