//! What main caught up into the directory, file by file, and where in each
//! file, using the two trees recorded by the worktree performing the follow.

use super::delivery::note::{Arrived, FileHunk};
use super::place::Place;
use aigit_plugin_kit::git as kit_git;
use std::collections::BTreeMap;

/// The most stretches of lines named for one file.
const MAX_STRETCHES: usize = 4;

/// One file's rendered spot description and its structured hunks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileSpot {
    pub text: String,
    pub hunks: Vec<FileHunk>,
    pub arrived: Arrived,
}

/// One follow step's diff on one file: the rendered post-step spot plus the
/// raw `-U0` diff hunks used to shift earlier unread hunks across line edits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StepSpot {
    pub spot: FileSpot,
    pub edits: Vec<kit_git::DiffHunk>,
}

impl FileSpot {
    /// Fold a subsequent follow step into this unread spot: shift earlier
    /// hunks across `next`'s line insertions and deletions, then union and
    /// coalesce with `next`'s own hunks.
    pub(super) fn apply_step(&mut self, next: &StepSpot) {
        let first = std::mem::take(&mut self.arrived);
        self.fold_spot(next);
        self.arrived = Arrived {
            old: first.old,
            base: first.base,
            ..next.spot.arrived.clone()
        };
    }

    fn fold_spot(&mut self, next: &StepSpot) {
        if next.spot.hunks.is_empty() {
            // Mode-only step (`chmod +x`): keep prior hunks/text intact (W20).
            if next.spot.text.is_empty() && next.edits.is_empty() {
                return;
            }
            *self = next.spot.clone();
            return;
        }
        if self.hunks.is_empty() {
            if !matches!(self.text.as_str(), "新加的文件" | "删掉了") {
                *self = next.spot.clone();
            }
            return;
        }
        let mut combined = shift_hunks(&self.hunks, &next.edits);
        combined.extend(next.spot.hunks.iter().cloned());
        self.hunks = coalesce_hunks(combined);
        self.text = where_text_for_file_hunks(&self.hunks);
    }
}

fn shift_hunks(prior: &[FileHunk], edits: &[kit_git::DiffHunk]) -> Vec<FileHunk> {
    let mut out = Vec::with_capacity(prior.len());
    for h in prior {
        if h.len == 0 {
            if let Some(shifted) = shift_deletion_hunk(h, edits) {
                out.push(shifted);
            }
            continue;
        }
        shift_range_hunk(h, edits, &mut out);
    }
    out
}

fn shift_deletion_hunk(h: &FileHunk, edits: &[kit_git::DiffHunk]) -> Option<FileHunk> {
    if h.start == 0 {
        for e in edits {
            if e.old_count == 0 && e.old_start == 0 {
                return None;
            }
            if e.old_count > 0 && e.old_start == 1 {
                return (e.new_count == 0).then(|| h.clone());
            }
        }
        return Some(h.clone());
    }
    let mut shift: isize = 0;
    for e in edits {
        if e.old_count == 0 {
            if e.old_start < h.start {
                shift += e.new_count as isize;
            } else {
                break;
            }
        } else {
            let e_hi = e.old_start + e.old_count - 1;
            if e_hi < h.start {
                shift += e.new_count as isize - e.old_count as isize;
            } else if e.old_start <= h.start {
                // Adjacent pure deletion covering `h.start`: move anchor to the
                // line before `e` so `coalesce_hunks` sums both counts (W20).
                if e.new_count == 0 {
                    return Some(FileHunk {
                        start: (e.old_start as isize - 1 + shift).max(0) as usize,
                        len: 0,
                        removed: h.removed,
                        heading: h.heading.clone(),
                    });
                }
                return None;
            } else {
                break;
            }
        }
    }
    Some(FileHunk {
        start: (h.start as isize + shift).max(0) as usize,
        len: 0,
        removed: h.removed,
        heading: h.heading.clone(),
    })
}

fn shift_range_hunk(h: &FileHunk, edits: &[kit_git::DiffHunk], out: &mut Vec<FileHunk>) {
    let mut cur_lo = h.start;
    let hi = h.start + h.len - 1;
    let mut shift: isize = 0;
    for e in edits {
        let delta = e.new_count as isize - e.old_count as isize;
        if e.old_count == 0 {
            if e.old_start < cur_lo {
                shift += delta;
            } else if e.old_start < hi {
                let new_lo = (cur_lo as isize + shift).max(1) as usize;
                out.push(FileHunk {
                    start: new_lo,
                    len: e.old_start - cur_lo + 1,
                    removed: h.removed,
                    heading: h.heading.clone(),
                });
                cur_lo = e.old_start + 1;
                shift += delta;
            } else {
                break;
            }
        } else {
            let e_lo = e.old_start;
            let e_hi = e.old_start + e.old_count - 1;
            if e_hi < cur_lo {
                shift += delta;
            } else if e_lo > hi {
                break;
            } else {
                if cur_lo < e_lo {
                    let new_lo = (cur_lo as isize + shift).max(1) as usize;
                    out.push(FileHunk {
                        start: new_lo,
                        len: e_lo - cur_lo,
                        removed: h.removed,
                        heading: h.heading.clone(),
                    });
                }
                shift += delta;
                if e_hi >= hi {
                    cur_lo = hi + 1;
                    break;
                }
                cur_lo = e_hi + 1;
            }
        }
    }
    if cur_lo <= hi {
        let new_lo = (cur_lo as isize + shift).max(1) as usize;
        out.push(FileHunk {
            start: new_lo,
            len: hi - cur_lo + 1,
            removed: h.removed,
            heading: h.heading.clone(),
        });
    }
}

fn coalesce_hunks(mut hunks: Vec<FileHunk>) -> Vec<FileHunk> {
    hunks.sort_by_key(|h| (h.start, h.len == 0));
    let mut merged: Vec<FileHunk> = Vec::with_capacity(hunks.len());
    for mut cur in hunks {
        if let Some(prev) = merged.last_mut() {
            if prev.len > 0 && cur.len > 0 {
                let prev_end = prev.start + prev.len - 1;
                let cur_end = cur.start + cur.len - 1;
                if cur.start <= prev_end + 1 && prev.heading == cur.heading {
                    let end = prev_end.max(cur_end);
                    prev.len = end - prev.start + 1;
                    continue;
                }
                if cur.start <= prev_end {
                    if cur_end <= prev_end {
                        continue;
                    }
                    cur.start = prev_end + 1;
                    cur.len = cur_end - prev_end;
                }
            } else if prev.len == 0 && cur.len == 0 && prev.start == cur.start {
                prev.removed = prev.removed.saturating_add(cur.removed);
                continue;
            }
        }
        merged.push(cur);
    }
    merged
}

/// One stretch the merge changed, in the file as it is now: from line
/// `start`, `len` lines (`len` 0: `removed` lines taken out after `start`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub start: usize,
    pub len: usize,
    pub removed: usize,
}

/// The files among `main_files` (changed by main between `start` and `base`)
/// whose content in the directory changed, each with where (`第 3 行、第 10–12 行`,
/// for Markdown also under which headings; empty when that cannot be said) and
/// the structured hunks behind that description.
///
/// When `diff` fails, returns `Err` instead of fabricating a
/// fallback diff against the directory's own edits.
pub fn caught_up_spots(
    place: &Place,
    start: &str,
    base: &str,
    main_files: &[String],
) -> Result<BTreeMap<String, StepSpot>, String> {
    if main_files.is_empty() {
        return Ok(BTreeMap::new());
    }
    let dirs = place.repo_dirs();
    let path_refs: Vec<&str> = main_files.iter().map(String::as_str).collect();
    let entries = kit_git::diff_raw_hunks_at(&dirs, start, base, &path_refs)
        .map_err(|e| format!("算不出主干带来了什么：{}", e.message))?;

    let (mut found, in_place, md_oids) = collect_diff_entries(entries);
    let md_blobs = fetch_md_blobs(&dirs, &md_oids)?;
    for InPlace {
        path,
        edits,
        hunks,
        md_oid,
        arrived,
    } in in_place
    {
        let per_hunk_headings = md_oid
            .as_deref()
            .and_then(|oid| md_blobs.get(oid))
            .map(|text| hunk_headings(text, &hunks));
        let file_hunks: Vec<FileHunk> = hunks
            .iter()
            .enumerate()
            .map(|(i, h)| FileHunk {
                start: h.start,
                len: h.len,
                removed: h.removed,
                heading: per_hunk_headings
                    .as_ref()
                    .and_then(|hs| hs.get(i).cloned())
                    .flatten(),
            })
            .collect();
        let text = where_text_for_file_hunks(&file_hunks);
        found.insert(
            path,
            StepSpot {
                spot: FileSpot {
                    text,
                    hunks: file_hunks,
                    arrived,
                },
                edits,
            },
        );
    }
    Ok(found)
}

struct InPlace {
    path: String,
    edits: Vec<kit_git::DiffHunk>,
    hunks: Vec<Hunk>,
    md_oid: Option<String>,
    arrived: Arrived,
}

fn collect_diff_entries(
    entries: Vec<kit_git::DiffEntry>,
) -> (BTreeMap<String, StepSpot>, Vec<InPlace>, Vec<String>) {
    let mut found = BTreeMap::new();
    let mut in_place = Vec::new();
    let mut md_oids = Vec::new();
    for entry in entries {
        if entry.path.is_empty() {
            continue;
        }
        let arrived = Arrived {
            old: entry.old_oid.clone(),
            new: entry.new_oid.clone(),
            ..Arrived::default()
        };
        match entry.status {
            'A' => {
                found.insert(
                    entry.path,
                    StepSpot {
                        spot: FileSpot {
                            text: "新加的文件".to_string(),
                            hunks: Vec::new(),
                            arrived,
                        },
                        edits: Vec::new(),
                    },
                );
            }
            'D' => {
                found.insert(
                    entry.path,
                    StepSpot {
                        spot: FileSpot {
                            text: "删掉了".to_string(),
                            hunks: Vec::new(),
                            arrived,
                        },
                        edits: Vec::new(),
                    },
                );
            }
            'T' if entry.new_mode == "120000" => {
                found.insert(
                    entry.path,
                    StepSpot {
                        spot: FileSpot {
                            text: "变成了符号链接".to_string(),
                            hunks: Vec::new(),
                            arrived,
                        },
                        edits: Vec::new(),
                    },
                );
            }
            _ => {
                let edits = entry.hunks;
                let hunks: Vec<Hunk> = edits
                    .iter()
                    .map(|h| Hunk {
                        start: h.new_start,
                        len: h.new_count,
                        removed: h.old_count,
                    })
                    .collect();
                let md_oid = if is_markdown(&entry.path)
                    && !hunks.is_empty()
                    && !entry.new_oid.is_empty()
                    && !entry.new_oid.bytes().all(|b| b == b'0')
                {
                    md_oids.push(entry.new_oid.clone());
                    Some(entry.new_oid)
                } else {
                    None
                };
                in_place.push(InPlace {
                    path: entry.path,
                    edits,
                    hunks,
                    md_oid,
                    arrived,
                });
            }
        }
    }
    (found, in_place, md_oids)
}

fn fetch_md_blobs(
    dirs: &aigit_plugin_kit::git::RepoDirs,
    md_oids: &[String],
) -> Result<BTreeMap<String, String>, String> {
    if md_oids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut unique_oids: Vec<&str> = Vec::with_capacity(md_oids.len());
    for oid in md_oids {
        if !unique_oids.contains(&oid.as_str()) {
            unique_oids.push(oid.as_str());
        }
    }
    let fetched = kit_git::cat_file_batch_at(dirs, &unique_oids)
        .map_err(|e| format!("算不出主干带来了什么：{}", e.message))?;
    Ok(unique_oids
        .into_iter()
        .zip(fetched)
        .filter_map(|(oid, bytes)| {
            let text = String::from_utf8_lossy(&bytes?).into_owned();
            Some((oid.to_string(), text))
        })
        .collect())
}

fn is_markdown(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

/// The heading (`#` … `######`, outside fenced code) for each hunk in order.
fn hunk_headings(text: &str, hunks: &[Hunk]) -> Vec<Option<String>> {
    let mut under: Vec<Option<String>> = Vec::new();
    let (mut current, mut fenced) = (None::<String>, false);
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fenced = !fenced;
        } else if !fenced && let Some(title) = heading(t) {
            current = Some(title);
        }
        under.push(current.clone());
    }
    hunks
        .iter()
        .map(|h| {
            let line = h.start.max(1);
            under.get(line - 1).or(under.last()).cloned().flatten()
        })
        .collect()
}

/// The headings (`#` … `######`, outside fenced code) the stretches are
/// under, each once, in order.
#[cfg(test)]
pub fn headings(text: &str, hunks: &[Hunk]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for title in hunk_headings(text, hunks).into_iter().flatten() {
        if !found.contains(&title) {
            found.push(title);
        }
    }
    found
}

/// Format [`FileHunk`]s into `第 3 行、第 10–12 行，在「送话」下`.
pub fn where_text_for_file_hunks(file_hunks: &[FileHunk]) -> String {
    let hunks: Vec<Hunk> = file_hunks
        .iter()
        .map(|h| Hunk {
            start: h.start,
            len: h.len,
            removed: h.removed,
        })
        .collect();
    let mut unique_headings: Vec<String> = Vec::new();
    for title in file_hunks.iter().filter_map(|h| h.heading.as_ref()) {
        if !unique_headings.contains(title) {
            unique_headings.push(title.clone());
        }
    }
    where_text(&hunks, &unique_headings)
}

/// Remove or shrink hunks covered by a 1-based inclusive line read `start..=end`.
/// Returns `true` if `hunks` changed.
pub fn subtract_read_range(hunks: &mut Vec<FileHunk>, start: usize, end: usize) -> bool {
    if start == 0 || end < start || hunks.is_empty() {
        return false;
    }
    let mut changed = false;
    let mut next = Vec::with_capacity(hunks.len());
    for h in hunks.drain(..) {
        if h.len == 0 {
            let covered = if h.start == 0 {
                start <= 1
            } else {
                start <= h.start && end >= h.start
            };
            if covered {
                changed = true;
            } else {
                next.push(h);
            }
            continue;
        }
        let lo = h.start;
        let hi = h.start.saturating_add(h.len - 1);
        if end < lo || start > hi {
            next.push(h);
            continue;
        }
        changed = true;
        if start > lo {
            next.push(FileHunk {
                start: lo,
                len: start - lo,
                removed: h.removed,
                heading: h.heading.clone(),
            });
        }
        if end < hi {
            next.push(FileHunk {
                start: end + 1,
                len: hi - end,
                removed: 0,
                heading: h.heading,
            });
        }
    }
    *hunks = next;
    changed
}

/// The title of a Markdown heading line.
pub(super) fn heading(line: &str) -> Option<String> {
    let level = line.chars().take_while(|c| *c == '#').count();
    let rest = &line[level..];
    if !(1..=6).contains(&level) || !(rest.is_empty() || rest.starts_with(' ')) {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim();
    (!title.is_empty()).then(|| title.to_string())
}

/// `第 3 行、第 10–12 行，在「送话」下`.
pub fn where_text(hunks: &[Hunk], headings: &[String]) -> String {
    let mut parts: Vec<String> = hunks
        .iter()
        .take(MAX_STRETCHES)
        .map(|h| match h.len {
            0 => format!("第 {} 行后删了 {} 行", h.start, h.removed),
            1 => format!("第 {} 行", h.start),
            n => format!("第 {}–{} 行", h.start, h.start + n - 1),
        })
        .collect();
    if hunks.len() > MAX_STRETCHES {
        parts.push(format!("另外 {} 处", hunks.len() - MAX_STRETCHES));
    }
    let mut text = parts.join("、");
    if !headings.is_empty() {
        let names: Vec<String> = headings.iter().map(|h| format!("「{h}」")).collect();
        text.push_str(&format!("，在{}下", names.join("")));
    }
    text
}

#[cfg(test)]
#[path = "caught_up_diff_tests.rs"]
mod tests;
