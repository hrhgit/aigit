//! Resolve sources from the actual follow interval, or from hook observations
//! when another session takes over an unfinished change in the same directory.

use super::{Kind, Origin};
use crate::core::delivery::note::Arrived;
use crate::core::overwrite::{Lost, edits_in};
use crate::core::place::Place;
use crate::core::snapshot::{CaughtUpStep, Snapshot};
use crate::core::state::DirState;
use crate::core::{record, who};
use aigit_plugin_kit::git;
use std::collections::{BTreeMap, BTreeSet};

pub(in crate::core) fn followed(
    state: &DirState,
    place: &Place,
    steps: &[CaughtUpStep],
) -> Vec<Origin> {
    // The directory may have caught up before the first tool in this session.
    let Some(base) = state.repo.base.as_deref() else {
        return Vec::new();
    };
    if state.session.agent_heads.is_empty() {
        return Vec::new();
    }
    let Some(first) = steps.iter().position(|s| s.base == base) else {
        return Vec::new();
    };
    let steps = &steps[first..];
    let mut visible = BTreeSet::new();
    for step in steps {
        if step.before_tree != step.after_tree {
            visible.extend(record::diff(place, &step.before_tree, &step.after_tree));
        }
    }
    if visible.is_empty() {
        return Vec::new();
    }
    // A single follow may carry several commits. Resolve the last one per
    // visible path, not the title of the tip for every file in the interval.
    let range = format!("{base}..{}", steps.last().unwrap().main);
    let log = place.git(&[
        "log",
        "--first-parent",
        "--diff-merges=first-parent",
        "--no-renames",
        "--no-ext-diff",
        "--no-relative",
        "--no-color",
        "--no-show-signature",
        "--no-notes",
        "--format=%x00%H%x00%B",
        "-z",
        "--name-status",
        &range,
        "--",
    ]);
    match log {
        Ok(log) => parse(&log, visible),
        Err(error) => {
            aigit_plugin_kit::warn!("aigit-agent: 读取同步提交失败：{error}");
            Vec::new()
        }
    }
}

/// The landings that brought `lost` into `path`, oldest first. Empty when
/// history does not say.
pub(in crate::core) fn behind(
    place: &Place,
    arrived: &Arrived,
    path: &str,
    lost: &Lost,
) -> Vec<Origin> {
    let range = format!("{}..{}", arrived.base, arrived.main);
    let log = match place.git(&[
        "--literal-pathspecs",
        "log",
        "--reverse",
        "--first-parent",
        "--diff-merges=first-parent",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-show-signature",
        "--no-notes",
        "--inter-hunk-context=0",
        "-U0",
        "--format=%x00%H%x00%B%x00",
        &range,
        "--",
        path,
    ]) {
        Ok(log) => log,
        Err(error) => {
            aigit_plugin_kit::warn!("aigit-agent: 查不到是哪个提交改了 {path}：{error}");
            return Vec::new();
        }
    };
    let fields: Vec<&str> = log.split('\0').skip(1).collect();
    let (commits, _) = fields.as_chunks::<3>();
    commits
        .iter()
        .filter(|[_, _, patch]| {
            lost.hunks.is_empty() || edits_in(patch).iter().any(|e| lost.came_with(e))
        })
        .map(|[id, message, _]| source(id, message, [(path.into(), Kind::Modified)].into()))
        .collect()
}

fn source(id: &str, message: &str, paths: BTreeMap<String, Kind>) -> Origin {
    Origin {
        id: id.into(),
        local: false,
        agent: git::trailers(message, "Aigit-Agent").into_iter().next(),
        subject: message
            .lines()
            .next()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string),
        paths,
        read_by: BTreeSet::new(),
        told: BTreeMap::new(),
    }
}

fn parse(log: &str, mut visible: BTreeSet<String>) -> Vec<Origin> {
    let mut groups = Vec::new();
    let mut fields = log.split_terminator('\0').peekable();
    while fields.next() == Some("") {
        let (Some(id), Some(message)) = (fields.next(), fields.next()) else {
            break;
        };
        let mut paths = BTreeMap::new();
        while fields.peek().is_some_and(|field| !field.is_empty()) {
            let (Some(status), Some(path)) = (fields.next(), fields.next()) else {
                break;
            };
            if visible.remove(path) {
                let kind = match status.trim() {
                    "A" => Kind::Added,
                    "D" => Kind::Deleted,
                    _ => Kind::Modified,
                };
                paths.insert(path.to_owned(), kind);
            }
        }
        if !paths.is_empty() {
            groups.push(source(id, message, paths));
        }
    }
    groups.reverse();
    groups
}

pub(in crate::core) fn handoff(state: &mut DirState, place: &Place, snap: &Snapshot) {
    let (Some(base), Some(version), Some(current)) = (
        snap.version_base.as_deref(),
        snap.version.as_deref(),
        state.session.id.clone(),
    ) else {
        return;
    };
    let files = record::diff(place, base, version);
    let objects = who::file_objects(&place.root, base, version, &files);
    let observations = match who::latest_in_dir(place, &files) {
        Ok(rows) => rows,
        Err(error) => {
            aigit_plugin_kit::warn!("aigit-agent: 读取本目录写入记录失败：{error}");
            return;
        }
    };
    let mut groups = BTreeMap::new();
    for (path, row) in observations {
        let Some((old, Some((object, mode)))) = objects.get(&path) else {
            continue;
        };
        let (Some(host), Some(session), Some(id)) = (
            row["host"].as_str(),
            row["session"].as_str(),
            row["after_version"].as_str(),
        ) else {
            continue;
        };
        // A shell publish alone cannot identify the writer. Match both the
        // observed bytes and mode with the currently open version.
        if row["path_source"] != "tool_report"
            || row["after_object"] != *object
            || row["after_mode"] != *mode
        {
            continue;
        }
        if session == current && state.session.host.as_deref() == Some(host) {
            // Resume only a still-active writer of this exact content. A
            // previous session's report provides context, never an address.
            let scoped = state
                .session
                .scoped(row["actor"].as_str().unwrap_or_default());
            let actor = scoped.as_str();
            if !state.session.writers.contains_key(&path)
                && (crate::core::state::Session::local_actor(actor).is_empty()
                    || state.session.agents.entry(actor).is_some_and(|e| !e.ended))
            {
                state.wrote(actor, &[path]);
            }
            continue;
        }
        let group = groups
            .entry((host.to_owned(), session.to_owned(), id.to_owned()))
            .or_insert_with(|| Origin {
                id: id.to_owned(),
                local: true,
                agent: Some(format!("{host}/{session}")),
                subject: None,
                paths: BTreeMap::new(),
                read_by: BTreeSet::new(),
                told: BTreeMap::new(),
            });
        group.paths.insert(
            path,
            if old.is_none() {
                Kind::Added
            } else {
                Kind::Modified
            },
        );
    }
    super::apply(state, groups.into_values().collect());
}
