//! Say what a landed commit was for once per receiver. Later commits of the
//! same work only add what has not been said yet.

use super::Origin;
use crate::core::place::Place;
use crate::core::state::{self, DirState};
use crate::core::turn_start::{self, Explained};
use std::collections::{BTreeMap, BTreeSet};

/// Work already introduced: `receiver -> name -> points said`.
pub(in crate::core) type Introduced = BTreeMap<String, BTreeMap<String, BTreeSet<String>>>;

/// What one receiver has been told, read under the worktree lock and written
/// back after the plugins have answered without it.
#[derive(Default)]
pub(in crate::core) struct Told {
    receiver: String,
    generation: u64,
    known: BTreeMap<String, BTreeSet<String>>,
    added: BTreeMap<String, BTreeSet<String>>,
    explained: BTreeMap<String, Explained>,
}

impl Told {
    pub(in crate::core) fn load(state: &DirState, receiver: &str) -> Self {
        let session = &state.session;
        Self {
            receiver: receiver.into(),
            generation: session.session_gen,
            known: session
                .introduced
                .get(receiver)
                .cloned()
                .unwrap_or_default(),
            ..Self::default()
        }
    }

    pub(in crate::core) fn ask<'a>(
        &mut self,
        place: &Place,
        groups: impl Iterator<Item = &'a Origin>,
    ) {
        let commits: Vec<_> = groups
            .filter(|group| !group.local)
            .map(|group| group.id.as_str())
            .collect();
        self.explained = turn_start::explain(place, &commits);
    }

    pub(in crate::core) fn explains(&self, group: &Origin) -> bool {
        self.explained.contains_key(&group.id)
    }

    pub(in crate::core) fn describe(&self, group: &Origin) -> Option<String> {
        let work = self.explained.get(&group.id)?;
        let said = self.known.get(&work.name);
        let points: Vec<_> = work
            .points
            .iter()
            .filter(|point| said.is_none_or(|said| !said.contains(*point)))
            .map(String::as_str)
            .collect();
        let mut text = if said.is_some() {
            format!("{}（前面介绍过）", work.name)
        } else {
            format!("{}：{}", work.name, work.text)
        };
        if !points.is_empty() {
            text.push_str(&format!("；{}", points.join("；")));
        }
        Some(text)
    }

    pub(in crate::core) fn mark(&mut self, group: &Origin) {
        let Some(work) = self.explained.get(&group.id) else {
            return;
        };
        for told in [&mut self.known, &mut self.added] {
            told.entry(work.name.clone())
                .or_default()
                .extend(work.points.iter().cloned());
        }
    }

    /// Merge with what sibling hooks recorded meanwhile. Losing this only
    /// repeats an introduction, so a failure never affects the reply.
    pub(in crate::core) fn save(self, place: &Place) {
        if self.added.is_empty() {
            return;
        }
        if let Err(error) = self.write(place) {
            aigit_plugin_kit::warn!("aigit-agent: 没能记下介绍过的来源：{error}");
        }
    }

    fn write(self, place: &Place) -> Result<(), String> {
        let mut locked = state::lock_light(&place.data(), &place.root.to_string_lossy())?;
        if locked.state.session.session_gen != self.generation {
            return Ok(());
        }
        locked.ensure_seen_loaded()?;
        let session = &mut locked.state.session;
        let told = session.introduced.entry(self.receiver).or_default();
        for (name, points) in self.added {
            told.entry(name).or_default().extend(points);
        }
        session.seen_dirty = true;
        locked.save(false)
    }
}
