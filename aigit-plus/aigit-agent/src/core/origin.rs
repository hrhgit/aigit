//! Source facts and text for annotations on changes visible in this worktree.

mod clues;
mod explain;
mod history;

use super::place::Place;
use super::state::DirState;
use super::texts;
use aigit_plugin_kit::short_id;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(super) use explain::{Introduced, Told};
pub(super) use history::{behind, followed, handoff};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Origin {
    pub(super) id: String,
    local: bool,
    pub(super) agent: Option<String>,
    subject: Option<String>,
    paths: BTreeMap<String, Kind>,
    /// Readers told about every file.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    read_by: BTreeSet<String>,
    /// Files named so far to readers of a source too long to list at once.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    told: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum Kind {
    Added,
    Modified,
    Deleted,
}

/// Newer updates replace sources for just the affected paths. Deletions
/// retire an annotation even when a later tool recreates the same name.
pub(super) fn apply(state: &mut DirState, updates: Vec<Origin>) {
    let session = &mut state.session;
    if updates.is_empty() {
        return;
    }
    let mut grouped = Vec::new();
    let mut replaced = BTreeSet::new();
    for mut group in updates
        .into_iter()
        .rev()
        .chain(session.origins.drain(..).rev())
    {
        group
            .paths
            .retain(|path, kind| replaced.insert(path.clone()) && *kind != Kind::Deleted);
        if !group.paths.is_empty() {
            grouped.push(group);
        }
    }
    grouped.reverse();
    session.replace_origins(grouped);
    session.seen_dirty = true;
    super::delivery::access::refresh(state);
}

impl Origin {
    pub(super) fn was_read_by(&self, agent: &str) -> bool {
        self.read_by.contains(agent)
    }

    pub(super) fn has_named(&self, agent: &str, path: &str) -> bool {
        self.was_read_by(agent) || self.told.get(agent).is_some_and(|told| told.contains(path))
    }

    /// The words of [`Self::describe`] for `first` reached `agent`.
    pub(super) fn mark_told(&mut self, agent: &str, first: &[String]) {
        let named = self.named(first);
        let told = self.told.entry(agent.to_owned()).or_default();
        told.extend(named);
        if self.paths.keys().all(|path| told.contains(path)) {
            self.told.remove(agent);
            self.read_by.insert(agent.to_owned());
        }
    }

    /// Files of one kind, those in `first` leading: a long list is cut, and
    /// the files at hand must not be the ones left out.
    fn listed(&self, kind: Kind, first: &[String]) -> Vec<String> {
        let (mut files, rest): (Vec<_>, Vec<_>) = self
            .paths
            .iter()
            .filter(|(_, k)| **k == kind)
            .map(|(path, _)| path.clone())
            .partition(|path| first.contains(path));
        files.extend(rest);
        files
    }

    /// The files [`Self::describe`] spells out.
    pub(super) fn named(&self, first: &[String]) -> BTreeSet<String> {
        [Kind::Added, Kind::Modified]
            .into_iter()
            .flat_map(|kind| self.listed(kind, first).into_iter().take(texts::MAX_FILES))
            .collect()
    }

    pub(super) fn contains(&self, path: &str) -> bool {
        self.paths.contains_key(path)
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = (&str, bool)> {
        self.paths
            .iter()
            .map(|(path, kind)| (path.as_str(), self.local || *kind == Kind::Added))
    }

    pub(super) fn short(&self) -> &str {
        short_id(&self.id)
    }

    /// `1234abcd“提交标题”`, when the title is known.
    pub(super) fn title(&self) -> Option<String> {
        let subject = self.subject.as_deref()?;
        Some(format!("{}“{subject}”", short_id(&self.id)))
    }

    pub(super) fn describe(&self, first: &[String]) -> String {
        let id = short_id(&self.id);
        let mut text = if self.local {
            format!("本目录其他会话留下的修改（记录 {id}）")
        } else {
            format!("主干同步了提交 {id}")
        };
        for (kind, verb) in [(Kind::Added, "新增"), (Kind::Modified, "修改")] {
            let files = self.listed(kind, first);
            if !files.is_empty() {
                text.push_str(&format!("，{verb}了{}", texts::files(&files)));
            }
        }
        text.push('。');
        text
    }

    /// Background added when the note is said. `work` names what the commit was
    /// for; without it the recorded session and commit title have to do.
    pub(super) fn details(
        &self,
        place: &Place,
        work: Option<String>,
        titles: &BTreeMap<String, String>,
    ) -> String {
        let mut context = Vec::new();
        if let Some(work) = work {
            context.push(work);
        } else {
            self.recorded(titles, &mut context);
        }
        context.extend(clues::details(place, self));
        if context.is_empty() {
            String::new()
        } else {
            texts::quoted(&context.join("，"))
        }
    }

    fn recorded(&self, titles: &BTreeMap<String, String>, context: &mut Vec<String>) {
        if let Some(agent) = &self.agent {
            context.push(format!("来源记录 {agent}"));
        }
        if let Some(subject) = &self.subject {
            context.push(format!("提交标题“{subject}”"));
        }
        if let Some(title) = self.agent.as_ref().and_then(|agent| titles.get(agent)) {
            context.push(format!("关联会话标题“{title}”"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_source_names_the_files_at_hand_and_remembers_which_it_named() {
        let name = |i: usize| format!("f{i:02}.txt");
        let paths = (1..=14).map(|i| (name(i), Kind::Added)).collect();
        let mut source: Origin = serde_json::from_value(serde_json::json!({
            "id": "1234567890", "local": false, "agent": null, "subject": null, "paths": {},
        }))
        .unwrap();
        source.paths = paths;
        assert!(source.describe(&[]).contains("另外 2 个文件"));

        source.mark_told("one", &[name(1)]);
        assert!(source.has_named("one", &name(1)) && source.has_named("one", &name(12)));
        assert!(!source.has_named("one", &name(14)) && !source.was_read_by("one"));
        assert!(source.describe(&[name(14)]).contains("新增了`f14.txt`"));

        source.mark_told("one", &[name(13), name(14)]);
        assert!(source.was_read_by("one") && source.told.is_empty());
        assert!(!source.has_named("two", &name(1)));
    }
}
