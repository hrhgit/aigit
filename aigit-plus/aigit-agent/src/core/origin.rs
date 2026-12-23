//! Passive file annotations. Keep paths alongside seen files, outside the todo
//! queue. A source describes a visible change, never an instruction to act.

mod access;
mod clues;
mod history;

use super::delivery::hook::inline_warnings;
use super::place::Place;
use super::state::{DirState, Session};
use super::texts;
use crate::contract::{Reply, ReplyCapabilities, Tool};
use aigit_plugin_kit::short_id;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(super) use history::{followed, handoff};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Origin {
    id: String,
    local: bool,
    agent: Option<String>,
    subject: Option<String>,
    paths: BTreeMap<String, Kind>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    read_by: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum Kind {
    Added,
    Modified,
    Deleted,
}

/// Newer updates replace sources for just the affected paths. Deletions
/// retire an annotation even when a later tool recreates the same name.
pub(super) fn apply(session: &mut Session, updates: Vec<Origin>) {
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
    session.origins = grouped;
    session.has_origins = !session.origins.is_empty();
    session.seen_dirty = true;
}

/// Collect the groups hit by this tool under the normal workdir lock. Do not
/// mark a directory listing as having read the files for overwrite checks.
pub(super) fn collect(
    place: &Place,
    tool: &Tool,
    state: &mut DirState,
    actor: &str,
    changed: &[String],
) -> Vec<Origin> {
    let session = &mut state.session;
    if session.origins.is_empty() {
        return Vec::new();
    }
    let access = access::Access::new(place, tool, changed);
    let seen = session.seen.get(actor);
    let mut hits = Vec::new();
    for group in &mut session.origins {
        if group.read_by.contains(actor) {
            continue;
        }
        // A known file already has a precise caught-up warning. Preserve
        // silent re-reads of that file, including partial reads.
        let hit = group.paths.iter().any(|(path, kind)| {
            let known =
                *kind == Kind::Modified && seen.is_some_and(|files| files.contains_key(path));
            access.matches(path, known && !group.local)
        });
        if hit {
            group.read_by.insert(actor.to_owned());
            session.seen_dirty = true;
            hits.push(group.clone());
        }
    }
    hits
}

/// Look up only the hosts represented in the delivered groups, once each,
/// after the workdir lock was released. Session names can change over time.
pub(super) fn append(
    place: &Place,
    replies: ReplyCapabilities,
    reply: Reply,
    hits: Vec<Origin>,
) -> Reply {
    if hits.is_empty() {
        return reply;
    }
    let titles = super::sessions::titles(
        &place.root,
        hits.iter()
            .filter_map(|group| group.agent.as_deref())
            .collect(),
    );
    let lines = hits
        .iter()
        .map(|group| group.describe(place, &titles))
        .collect::<Vec<_>>();
    inline_warnings(replies, reply, &lines)
}

impl Origin {
    fn describe(&self, place: &Place, titles: &BTreeMap<String, String>) -> String {
        let id = short_id(&self.id);
        let mut text = if self.local {
            format!("本目录其他会话留下的修改（记录 {id}）")
        } else {
            format!("主干同步了提交 {id}")
        };
        for (kind, verb) in [(Kind::Added, "新增"), (Kind::Modified, "修改")] {
            let files: Vec<_> = self
                .paths
                .iter()
                .filter(|(_, k)| **k == kind)
                .map(|(p, _)| p.clone())
                .collect();
            if !files.is_empty() {
                text.push_str(&format!("，{verb}了{}", texts::files(&files)));
            }
        }
        text.push('。');
        let mut context = Vec::new();
        if let Some(agent) = &self.agent {
            if let Some(title) = titles.get(agent) {
                context.push(format!("关联会话标题“{title}”"));
            }
            context.push(format!("来源记录 {agent}"));
        }
        if let Some(subject) = &self.subject {
            context.push(format!("提交标题“{subject}”"));
        }
        context.extend(clues::details(place, self));
        if !context.is_empty() {
            text.push_str(&texts::quoted(&context.join("，")));
        }
        text
    }
}
