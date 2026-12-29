//! Resolve the immutable commit trailers and the current worktree locations
//! once per group of failures. Delivery takes a fresh view of the locations.

use super::TellTarget;
use crate::Result;
use crate::config::Config;
use crate::git::{Repo, trailers};
use crate::notify::{self, DirMiss};
use crate::state::FailureRow;
use aigit_plugin_kit::{center, git};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) struct Owners {
    changes: BTreeMap<String, String>,
    dirs: BTreeMap<String, std::result::Result<String, DirMiss>>,
}

impl Owners {
    pub(crate) fn load<'a>(repo: &Repo, commits: impl Iterator<Item = &'a str>) -> Result<Self> {
        let commits: Vec<_> = commits.collect::<BTreeSet<_>>().into_iter().collect();
        let objects = git::cat_file_batch(&repo.common_dir, &commits)?;
        let mut changes = BTreeMap::new();
        for (commit, raw) in commits.into_iter().zip(objects) {
            let Some(raw) = raw else { continue };
            let data = String::from_utf8_lossy(&raw);
            if let Some((_, message)) = data.split_once("\n\n")
                && let Some(change) = trailers(message, "Aigit-Change").pop()
            {
                changes.insert(commit.to_owned(), change);
            }
        }
        let ids: Vec<_> = changes
            .values()
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let response = center::changes(&repo.common_dir, &ids, false).unwrap_or_default();
        let dirs = ids
            .into_iter()
            .enumerate()
            .map(|(index, id)| {
                (
                    id.to_owned(),
                    notify::parse_dir(&response["changes"][index]),
                )
            })
            .collect();
        Ok(Self { changes, dirs })
    }

    pub(crate) fn assign<'a>(
        repo: &Repo,
        rows: impl IntoIterator<Item = &'a mut FailureRow>,
    ) -> Result<Self> {
        let rows: Vec<_> = rows.into_iter().collect();
        let owners = Self::load(
            repo,
            rows.iter().filter_map(|row| row.culprit_commit.as_deref()),
        )?;
        for row in rows {
            let Some(commit) = &row.culprit_commit else {
                continue;
            };
            row.culprit_change = owners.changes.get(commit).cloned();
            row.culprit_external = row.culprit_change.is_none();
            row.culprit_dir = row
                .culprit_change
                .as_ref()
                .and_then(|id| match &owners.dirs[id] {
                    Ok(dir) => Some(dir.clone()),
                    Err(miss) => miss.path.clone(),
                });
        }
        Ok(owners)
    }

    pub(crate) fn local_dir(&self, commit: &str) -> Option<&str> {
        let change = self.changes.get(commit)?;
        self.dirs[change].as_deref().ok()
    }

    pub(crate) fn is_remote(&self, config: &Config, commit: &str) -> bool {
        self.changes.get(commit).is_some_and(|change| {
            self.dirs[change]
                .as_ref()
                .is_err_and(|miss| miss.belongs_elsewhere(config))
        })
    }

    pub(super) fn target(&self, config: &Config, commit: &str) -> TellTarget {
        let Some(change) = self.changes.get(commit) else {
            return TellTarget::Held {
                reason: "external_commit",
                dir: None,
                change: None,
            };
        };
        match &self.dirs[change] {
            Ok(dir) => TellTarget::Local {
                dir: dir.clone(),
                change: change.clone(),
            },
            Err(miss) if miss.belongs_elsewhere(config) => TellTarget::Remote,
            Err(miss) => TellTarget::Held {
                reason: miss.reason,
                dir: miss.path.clone(),
                change: Some(change.clone()),
            },
        }
    }
}
