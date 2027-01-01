//! 一轮持有 round.lock。更改引用时仍带旧值，防止覆盖同一期间的外部写入。
use crate::{Repo, Result, refs};
use std::collections::BTreeMap;
use std::fmt::Write as _;

#[derive(Default)]
pub(crate) struct Tracking {
    pub shared: Option<String>,
    pub seen: BTreeMap<String, String>,
    pub accepted: BTreeMap<String, String>,
}

impl Tracking {
    pub(crate) fn read(
        repo: &Repo,
        remote: &str,
        shared: Option<&str>,
        versions: bool,
    ) -> Result<Self> {
        let seen = refs::local_seen_machines_prefix(remote);
        let accepted = refs::local_remote_machines_prefix(remote);
        let mut prefixes: Vec<_> = shared.into_iter().collect();
        if versions {
            prefixes.extend([seen.as_str(), accepted.as_str()]);
        }
        let mut tracking = Self::default();
        for (name, oid) in repo.list_refs_many(&prefixes)? {
            if shared == Some(name.as_str()) {
                tracking.shared = Some(oid);
            } else if let Some(machine) = refs::parse_prefixed_machine(&seen, &name) {
                tracking.seen.insert(machine.into(), oid);
            } else if let Some(machine) = refs::parse_prefixed_machine(&accepted, &name) {
                tracking.accepted.insert(machine.into(), oid);
            }
        }
        Ok(tracking)
    }
}

#[derive(Default)]
pub(crate) struct Updates(String);

impl Updates {
    pub(crate) fn set(&mut self, name: &str, old: Option<&str>, new: Option<&str>) {
        if old == new {
            return;
        }
        match (old, new) {
            (Some(old), None) => writeln!(self.0, "delete {name} {old}").unwrap(),
            (None, Some(new)) => writeln!(self.0, "create {name} {new}").unwrap(),
            (Some(old), Some(new)) => writeln!(self.0, "update {name} {new} {old}").unwrap(),
            (None, None) => unreachable!(),
        }
    }

    pub(crate) fn write(self, repo: &Repo) -> Result<()> {
        if !self.0.is_empty() {
            repo.run_input(&["update-ref", "--stdin"], Some(self.0.as_bytes()))?
                .checked(|| "批量更新跟踪引用".into())?;
        }
        Ok(())
    }
}
