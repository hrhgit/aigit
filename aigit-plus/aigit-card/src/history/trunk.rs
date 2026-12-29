use super::changes;
use aigit_plugin_kit::{
    Result,
    git::{self, Git},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LandingState {
    Live,
    Missing,
    Reverted,
    Parked,
}

#[derive(Default, Serialize, Deserialize)]
pub struct TrunkState {
    main: Option<String>,
    reverted: HashSet<String>,
    active_parks: HashMap<String, Vec<String>>,
    #[serde(skip)]
    parked: HashSet<String>,
    #[serde(skip)]
    statuses: RefCell<HashMap<String, LandingState>>,
    #[serde(skip)]
    relandings: RefCell<HashMap<String, bool>>,
}

impl TrunkState {
    pub fn read(git: &Git) -> Result<Self> {
        let Some(main) = git.commit(git::MAIN_REF)? else {
            return Ok(Self::default());
        };
        Self::at(git, &main)
    }

    pub(super) fn at(git: &Git, main: &str) -> Result<Self> {
        let mut state = changes::cached::<Self>(git, "trunk").unwrap_or_default();
        if state.main.as_deref() != Some(main) {
            if !state.advance(git, main) {
                state = Self::default();
                let out = git.checked(&[
                    "log",
                    "--topo-order",
                    "--reverse",
                    "-z",
                    "--format=%B",
                    "--extended-regexp",
                    "--grep=^Aigit-(Park|Unpark|Revert): ",
                    main,
                ])?;
                for msg in out.records() {
                    state.apply(&msg);
                }
            }
            state.main = Some(main.to_owned());
            changes::save(git, "trunk", &state);
        }
        state.parked = state.active_parks.values().flatten().cloned().collect();
        Ok(state)
    }

    // 只在一条连续的父链上追加。合并、改写或历史缺失时，需按原拓扑顺序重建。
    fn advance(&mut self, git: &Git, main: &str) -> bool {
        let Some(previous) = self.main.clone() else {
            return false;
        };
        let range = format!("{previous}..{main}");
        let Ok(out) = git.checked(&[
            "log",
            "--first-parent",
            "--reverse",
            "-z",
            "--format=%H %P%n%B",
            &range,
        ]) else {
            return false;
        };
        let mut parent = previous;
        for record in out.records() {
            let Some((header, body)) = record.split_once('\n') else {
                return false;
            };
            let Some((oid, parents)) = header.split_once(' ') else {
                return false;
            };
            if parents != parent {
                return false;
            }
            self.apply(body);
            parent = oid.to_owned();
        }
        parent == main
    }

    fn apply(&mut self, msg: &str) {
        self.reverted.extend(git::trailers(msg, "Aigit-Revert"));
        if let Some(id) = git::trailers(msg, "Aigit-Park").pop() {
            let oids = git::trailers(msg, "Aigit-Parked");
            if !oids.is_empty() {
                self.active_parks.insert(id, oids);
            }
        }
        if let Some(id) = git::trailers(msg, "Aigit-Unpark").pop() {
            self.active_parks.remove(&id);
        }
    }

    pub fn is_parked(&self, commit: &str) -> bool {
        self.parked.contains(commit)
    }

    pub fn status(&self, git: &Git, commit: &str) -> Result<LandingState> {
        let Some(main) = self.main.as_deref() else {
            return Ok(LandingState::Missing);
        };
        if let Some(&status) = self.statuses.borrow().get(commit) {
            return Ok(status);
        }
        let status = if !git.is_reachable_ancestor(commit, main)? {
            LandingState::Missing
        } else if self.reverted.contains(commit) {
            LandingState::Reverted
        } else if self.parked.contains(commit) {
            LandingState::Parked
        } else {
            LandingState::Live
        };
        self.statuses.borrow_mut().insert(commit.to_owned(), status);
        Ok(status)
    }

    /// 换机后原始落地仍是交付记录。只有主干上同一版本的新落地才能替代它。
    pub fn has_relanding(&self, git: &Git, version: &str) -> Result<bool> {
        let Some(main) = self.main.as_deref() else {
            return Ok(false);
        };
        if let Some(&found) = self.relandings.borrow().get(version) {
            return Ok(found);
        }
        let pattern = format!("Aigit-Version: {version}");
        let out = git.checked(&[
            "log",
            "-z",
            "--format=%H%n%B",
            "--fixed-strings",
            "--grep",
            &pattern,
            main,
        ])?;
        let found = out.records().iter().any(|entry| {
            entry.split_once('\n').is_some_and(|(oid, message)| {
                !self.reverted.contains(oid)
                    && !self.parked.contains(oid)
                    && !git::trailers(message, "Aigit-Change").is_empty()
                    && git::trailers(message, "Aigit-Version").as_slice() == [version]
                    && ["Aigit-Revert", "Aigit-Rollback", "Aigit-Rollback-Upto"]
                        .into_iter()
                        .all(|key| git::trailers(message, key).is_empty())
            })
        });
        self.relandings
            .borrow_mut()
            .insert(version.to_owned(), found);
        Ok(found)
    }
}
