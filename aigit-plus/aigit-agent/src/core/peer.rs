//! Peer-change inspection, HEAD-containment detection, peer session activity
//! lookup, and combined per-file peer note delivery.

use super::config::Config;
use super::delivery::note::{CORE, Note};
use super::place::Place;
use super::state::{self, ReadResult};
use super::texts;
use aigit_plugin_kit::fsutil::normalize_path;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Key prefix for peer-conflict notes stored in `DirState::inbox.notes`.
pub const KEY_PREFIX: &str = "peer:";

/// Key for the peer-conflict note tracking `change_id`.
pub fn key_for(change_id: &str) -> String {
    format!("{KEY_PREFIX}{change_id}")
}

/// Whether a conflicting peer workdir is actively being edited, its agent
/// session has ended, or it has been quiet for at least `alarmAfter`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PeerActivity {
    #[default]
    Active,
    Ended,
    /// Quiet for at least `alarmAfter`; rounded down to whole minutes when >= 60s.
    Quiet {
        secs: u64,
    },
}

/// Structured peer metadata attached to `peer:*` notes so delivery can merge
/// multiple peers on the same file into a single accurate sentence.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeerMeta {
    pub change: String,
    /// Workdir path when known and not gone (`None` when gone or unknown).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// True when the center reported `dir.gone == true`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dir_gone: bool,
    pub activity: PeerActivity,
}

impl PeerMeta {
    /// Whether this peer is no longer actively being edited (workdir gone,
    /// session ended, or quiet past `alarmAfter`).
    pub fn is_stale(&self) -> bool {
        self.dir_gone || self.activity != PeerActivity::Active
    }
}

/// Collect the sorted, deduplicated set of known directory paths (self plus
/// peers) used to disambiguate duplicate directory basenames.
pub fn collect_dirs<'a>(
    self_dir: &'a str,
    metas: impl IntoIterator<Item = &'a PeerMeta>,
) -> Vec<&'a str> {
    let mut dirs: BTreeSet<&'a str> = BTreeSet::new();
    if !self_dir.is_empty() {
        dirs.insert(self_dir);
    }
    for meta in metas {
        if let Some(dir) = meta.dir.as_deref().filter(|d| !d.is_empty()) {
            dirs.insert(dir);
        }
    }
    dirs.into_iter().collect()
}

/// Result of inspecting one conflicting peer change against this workdir.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InspectResult {
    /// Peer's latest version has no uncommitted edits and all of its commits
    /// are already in this directory's `HEAD`; suppress the note.
    Contained,
    /// Peer is a genuine conflict to keep and phrase using `PeerMeta`.
    Visible(PeerMeta),
}

/// Whether `note` is a core peer-conflict note (`peer:*`).
pub fn is_peer_note(note: &Note) -> bool {
    note.from == CORE && !note.todo && note.key.starts_with(KEY_PREFIX)
}

/// Inspect one peer change item returned by `op: "changes" (with: ["dir"])`.
pub fn inspect(
    place: &Place,
    my_head: Option<&str>,
    change_id: &str,
    item: Option<&Value>,
    at: u64,
    alarm_after: &mut Option<u64>,
) -> InspectResult {
    let Some(item) = item else {
        return InspectResult::Visible(PeerMeta {
            change: change_id.to_string(),
            dir: None,
            dir_gone: false,
            activity: PeerActivity::Active,
        });
    };
    if commits_in_head(place, my_head, &item["latest"]) {
        return InspectResult::Contained;
    }
    let dir_obj = &item["dir"];
    let gone = dir_obj["gone"].as_bool();
    let path = dir_obj["path"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let meta = match (gone, path) {
        (Some(true), path) => {
            let activity = match path
                .as_deref()
                .map(|p| peer_activity(place, p, at, alarm_after))
            {
                Some(PeerActivity::Quiet { secs }) => PeerActivity::Quiet { secs },
                _ => PeerActivity::Ended,
            };
            PeerMeta {
                change: change_id.to_string(),
                dir: None,
                dir_gone: true,
                activity,
            }
        }
        (Some(false), Some(p)) => {
            let activity = peer_activity(place, &p, at, alarm_after);
            PeerMeta {
                change: change_id.to_string(),
                dir: Some(p),
                dir_gone: false,
                activity,
            }
        }
        (_, path) => PeerMeta {
            change: change_id.to_string(),
            dir: path,
            dir_gone: false,
            activity: PeerActivity::Active,
        },
    };
    InspectResult::Visible(meta)
}

/// Whether the peer's latest version has no uncommitted edits beyond its `head`
/// commit AND every commit in it is already in `my_head` (either as a direct
/// ancestor or matched by `git cherry` patch-id).
fn commits_in_head(place: &Place, my_head: Option<&str>, latest: &Value) -> bool {
    let Some(my_head) = my_head.filter(|s| !s.is_empty()) else {
        return false;
    };
    if !latest.is_object() {
        return false;
    }
    let ver_commit = latest["commit"].as_str().filter(|s| !s.is_empty());
    let ver_tree = latest["tree"].as_str().filter(|s| !s.is_empty());
    let other_base = latest["base"].as_str().filter(|s| !s.is_empty());
    let other_head = latest["head"].as_str().filter(|s| !s.is_empty());

    let Some(head) = other_head else {
        let Some(commit) = ver_commit else {
            return false;
        };
        if other_base == Some(commit) {
            return false;
        }
        return place.is_ancestor(commit, my_head);
    };

    // Fast path: no local commits beyond base means all edits are uncommitted.
    if other_base == Some(head) {
        return false;
    }
    let Some(expected_tree) = ver_tree else {
        return false;
    };
    if !place.tree_equals(head, expected_tree) {
        return false;
    }
    if place.is_ancestor(head, my_head) {
        return true;
    }
    all_commits_cherry_matched(place, my_head, head, other_base)
}

fn all_commits_cherry_matched(
    place: &Place,
    my_head: &str,
    other_head: &str,
    other_base: Option<&str>,
) -> bool {
    let mut args = vec!["cherry", my_head, other_head];
    if let Some(base) = other_base {
        let expr = format!("{base}^{{commit}}");
        if place
            .git_code(&["rev-parse", "--verify", "--quiet", &expr])
            .is_ok_and(|(code, _)| code == 0)
        {
            args.push(base);
        }
    }
    match place.git(&args) {
        Ok(out) => parse_cherry_all_present(&out),
        Err(e) => {
            aigit_plugin_kit::warn!("aigit-agent: 检查对方提交是否已并入失败：{e}");
            false
        }
    }
}

/// True iff `git cherry` output lists at least one equivalent (`- `) commit and
/// zero missing (`+ `) commits.
pub(crate) fn parse_cherry_all_present(stdout: &str) -> bool {
    let mut saw_minus = false;
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if line.starts_with("+ ") {
            return false;
        }
        if line.starts_with("- ") {
            saw_minus = true;
        } else {
            return false;
        }
    }
    saw_minus
}

fn read_peer_state(data: &Path, peer_dir: &str) -> Result<ReadResult, String> {
    let first = state::read(data, peer_dir)?;
    if !matches!(first, ReadResult::Missing) {
        return Ok(first);
    }
    let norm = normalize_path(Path::new(peer_dir));
    let norm_str = norm.to_string_lossy();
    if norm_str != peer_dir {
        return state::read(data, &norm_str);
    }
    Ok(ReadResult::Missing)
}

fn peer_activity(
    place: &Place,
    peer_dir: &str,
    at: u64,
    alarm_after: &mut Option<u64>,
) -> PeerActivity {
    let peer_state = match read_peer_state(&place.data(), peer_dir) {
        Ok(ReadResult::Ok(st)) => st,
        Ok(ReadResult::Missing | ReadResult::Corrupt { .. }) => return PeerActivity::Active,
        Ok(ReadResult::UnsupportedFormat { reason, .. }) => {
            aigit_plugin_kit::warn!("aigit-agent: 读取对方目录状态失败：{reason}");
            return PeerActivity::Active;
        }
        Err(e) => {
            aigit_plugin_kit::warn!("aigit-agent: 读取对方目录状态失败：{e}");
            return PeerActivity::Active;
        }
    };
    if peer_state.session.ended.is_some() {
        return PeerActivity::Ended;
    }
    let lim = *alarm_after.get_or_insert_with(|| Config::load_for(place).alarm_after);
    if let Some(elapsed) = peer_state.session.quiet_secs(at, lim) {
        let secs = if elapsed >= 60 {
            (elapsed / 60) * 60
        } else {
            elapsed
        };
        return PeerActivity::Quiet { secs };
    }
    PeerActivity::Active
}

/// One merged peer-conflict sentence ready to add to a delivery [`texts::Message`].
pub struct PeerDeliveryGroup {
    pub note_indices: Vec<usize>,
    pub files: Vec<String>,
    pub text: String,
}

/// Merge triggered `peer:*` notes (`(note_index, mentioned_files)`) so that
/// every file touched in this delivery appears in at most one sentence naming
/// all peers conflicting on it (and files sharing the same peer set share one
/// sentence).
pub fn group_peer_hits(
    self_dir: &str,
    notes: &[Note],
    hits: &[(usize, Vec<String>)],
) -> Vec<PeerDeliveryGroup> {
    if hits.is_empty() {
        return Vec::new();
    }
    let mut metas: BTreeMap<usize, &PeerMeta> = BTreeMap::new();
    for (idx, files) in hits {
        if files.is_empty() {
            continue;
        }
        let Some(meta) = notes[*idx].peer.as_ref() else {
            continue;
        };
        metas.insert(*idx, meta);
    }
    if metas.is_empty() {
        return Vec::new();
    }
    let all_dirs = collect_dirs(self_dir, metas.values().copied());

    let mut by_file: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, files) in hits {
        if !metas.contains_key(idx) {
            continue;
        }
        for f in files {
            let entry = by_file.entry(f.clone()).or_default();
            if !entry.contains(idx) {
                entry.push(*idx);
            }
        }
    }
    fn sort_key<'a>(m: &'a PeerMeta, all_dirs: &[&str]) -> (bool, &'a str, &'a str) {
        let name = m
            .dir
            .as_deref()
            .map(|d| texts::dir_display_name(d, all_dirs))
            .unwrap_or("");
        (m.is_stale(), name, m.change.as_str())
    }
    for peer_list in by_file.values_mut() {
        peer_list.sort_by(|a, b| {
            sort_key(metas[a], &all_dirs)
                .cmp(&sort_key(metas[b], &all_dirs))
                .then_with(|| a.cmp(b))
        });
    }

    let mut groups: Vec<(Vec<usize>, Vec<String>)> = Vec::new();
    for (file, peer_list) in by_file {
        if let Some((_, files)) = groups.iter_mut().find(|(ps, _)| *ps == peer_list) {
            files.push(file);
        } else {
            groups.push((peer_list, vec![file]));
        }
    }
    groups
        .into_iter()
        .map(|(note_indices, files)| {
            let peer_refs: Vec<&PeerMeta> = note_indices.iter().map(|i| metas[i]).collect();
            let text = texts::peer_group(&peer_refs, &files, &all_dirs);
            PeerDeliveryGroup {
                note_indices,
                files,
                text,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cherry_parser_matches_only_when_all_commits_present() {
        assert!(!parse_cherry_all_present(""));
        assert!(parse_cherry_all_present(
            "- aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"
        ));
        assert!(!parse_cherry_all_present(
            "- aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n+ bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n"
        ));
        assert!(!parse_cherry_all_present(
            "+ aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"
        ));
    }
}
