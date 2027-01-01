//! Resolve the immutable commit trailers and the current worktree locations
//! once per group of failures. Delivery takes a fresh view of the locations.

use crate::Result;
use crate::git::{Repo, trailers};
use crate::state::FailureRow;
use aigit_plugin_kit::aigit;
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
            .map(|(index, id)| (id.to_owned(), parse_dir(&response["changes"][index])))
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
}
/// Lookup failure for a change's local working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirMiss {
    /// Known path reported by the local center, if any.
    pub path: Option<String>,
}

/// Local working directory of a change from the center.
pub fn dir_of(repo: &Repo, change: &str) -> std::result::Result<String, DirMiss> {
    let response =
        aigit_plugin_kit::center::changes(&repo.common_dir, &[change], false).unwrap_or_default();
    parse_dir(&response["changes"][0])
}

pub(crate) fn parse_dir(entry: &serde_json::Value) -> std::result::Result<String, DirMiss> {
    let dir = &entry["dir"];
    match aigit::parse_change_dir(dir) {
        Ok(path) => Ok(path),
        Err(_) => Err(DirMiss {
            path: dir["path"].as_str().map(str::to_string),
        }),
    }
}
