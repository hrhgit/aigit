//! What main caught up into the directory, file by file, and where in each
//! file: what the agent read before is what the directory held (the newest
//! version recorded there); main's new content is merged into that as git
//! would, and only what the merge changed counts. The agent's own work
//! coming back from main (its landing, perhaps changed further since) is
//! already in what it held and changes nothing.

use super::note::FileHunk;
use super::place::Place;
use aigit_plugin_kit::git as kit_git;
use std::collections::BTreeMap;

/// The most stretches of lines named for one file.
const MAX_STRETCHES: usize = 4;

/// How a directory's last recorded version (`before`) relates to the catch-up
/// window `start..base`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeforeRef<'a> {
    /// Directory held main at `start` (or no related recorded version).
    None,
    /// `before` is directly on/after `start` (`start` is an ancestor of `before`).
    Direct { before: &'a str },
    /// `before` was recorded on an older main `v_base` that precedes `start`:
    /// compare `merge(v_base, before, start)` against `merge(v_base, before, base)`
    /// so both prior main changes (`v_base..start`) and the directory's own work
    /// (`v_base..before`, including when landed in `start..base`) are excluded.
    Rebased { v_base: &'a str, before: &'a str },
}

/// One file's rendered spot description and its structured hunks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileSpot {
    pub text: String,
    pub hunks: Vec<FileHunk>,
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
/// When `merge-tree` or `diff` fails, returns `Err` instead of fabricating a
/// fallback diff against the directory's own edits.
pub fn caught_up_spots(
    place: &Place,
    start: &str,
    before: BeforeRef<'_>,
    base: &str,
    main_files: &[String],
) -> Result<BTreeMap<String, FileSpot>, String> {
    if main_files.is_empty() {
        return Ok(BTreeMap::new());
    }
    let Some((from, to, left_out)) = diff_endpoints(place, start, before, base)? else {
        return Ok(BTreeMap::new());
    };
    let dirs = place.repo_dirs();
    let path_refs: Vec<&str> = main_files.iter().map(String::as_str).collect();
    let entries = kit_git::diff_raw_hunks_at(&dirs, &from, &to, &path_refs)
        .map_err(|e| format!("算不出主干带来了什么：{}", e.message))?;

    let (mut found, in_place, md_oids) = collect_diff_entries(entries, &left_out);
    let md_blobs = fetch_md_blobs(&dirs, &md_oids)?;
    for (path, hunks, md_oid) in in_place {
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
            FileSpot {
                text,
                hunks: file_hunks,
            },
        );
    }
    Ok(found)
}

fn diff_endpoints(
    place: &Place,
    start: &str,
    before: BeforeRef<'_>,
    base: &str,
) -> Result<Option<(String, String, Vec<String>)>, String> {
    match before {
        BeforeRef::None => Ok(Some((start.to_string(), base.to_string(), Vec::new()))),
        BeforeRef::Direct { before } => {
            let (tree, conflicted) = merged(place, start, before, base)?;
            Ok(Some((before.to_string(), tree, conflicted)))
        }
        BeforeRef::Rebased { v_base, before } => {
            let (from_tree, mut left_from) = merged(place, v_base, before, start)?;
            let (to_tree, left_to) = merged(place, v_base, before, base)?;
            left_from.extend(left_to);
            if from_tree == to_tree && left_from.is_empty() {
                return Ok(None);
            }
            Ok(Some((from_tree, to_tree, left_from)))
        }
    }
}

type InPlaceEntry = (String, Vec<Hunk>, Option<String>);

fn collect_diff_entries(
    entries: Vec<kit_git::DiffEntry>,
    left_out: &[String],
) -> (BTreeMap<String, FileSpot>, Vec<InPlaceEntry>, Vec<String>) {
    let mut found = BTreeMap::new();
    let mut in_place = Vec::new();
    let mut md_oids = Vec::new();
    for entry in entries {
        if entry.path.is_empty() || left_out.iter().any(|c| c == &entry.path) {
            continue;
        }
        match entry.status {
            'A' => {
                found.insert(
                    entry.path,
                    FileSpot {
                        text: "新加的文件".to_string(),
                        hunks: Vec::new(),
                    },
                );
            }
            'D' => {
                found.insert(
                    entry.path,
                    FileSpot {
                        text: "删掉了".to_string(),
                        hunks: Vec::new(),
                    },
                );
            }
            _ => {
                let hunks: Vec<Hunk> = entry
                    .hunks
                    .into_iter()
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
                in_place.push((entry.path, hunks, md_oid));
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

/// `before` with main's changes since `start` merged in, as git would: the
/// tree, and the files git would stop at.
fn merged(
    place: &Place,
    start: &str,
    before: &str,
    base: &str,
) -> Result<(String, Vec<String>), String> {
    let merge_base = format!("--merge-base={start}");
    let args = [
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        &merge_base,
        before,
        base,
    ];
    let (code, out) = place
        .git_code(&args)
        .map_err(|e| format!("算不出主干带来了什么：{e}"))?;
    let mut lines = out.lines();
    let Some(tree) = lines.next().map(str::trim).filter(|t| !t.is_empty()) else {
        return Err("算不出主干带来了什么：merge-tree 未输出树对象".to_string());
    };
    let conflicted = if code == 1 {
        lines
            .map(str::to_string)
            .filter(|l| !l.is_empty())
            .collect()
    } else {
        Vec::new()
    };
    Ok((tree.to_string(), conflicted))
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
fn heading(line: &str) -> Option<String> {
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
mod tests {
    use super::*;

    #[test]
    fn headings_skip_code_and_name_each_once() {
        let text = "# Top\n\n## 送话\nline\n```\n# not a heading\n```\nmore\n## 说什么\nx\n";
        let at = |start| Hunk {
            start,
            len: 1,
            removed: 1,
        };
        assert_eq!(headings(text, &[at(4), at(8)]), vec!["送话"]);
        assert_eq!(headings(text, &[at(4), at(10)]), vec!["送话", "说什么"]);
        assert_eq!(headings(text, &[at(1)]), vec!["Top"]);
        let many: Vec<Hunk> = (1..=6).map(at).collect();
        assert!(where_text(&many, &[]).ends_with("另外 2 处"));
        assert_eq!(
            where_text(
                &[
                    Hunk {
                        start: 3,
                        len: 1,
                        removed: 1,
                    },
                    Hunk {
                        start: 11,
                        len: 2,
                        removed: 0,
                    },
                ],
                &[]
            ),
            "第 3 行、第 11–12 行"
        );
    }

    #[test]
    fn merge_tree_failure_returns_error_instead_of_fallback() {
        let tmp =
            std::env::temp_dir().join(format!("aigit-agent-caught-up-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(&tmp)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        let place = Place::dummy(tmp.clone());
        let err = caught_up_spots(
            &place,
            "1111111111111111111111111111111111111111",
            BeforeRef::Direct {
                before: "2222222222222222222222222222222222222222",
            },
            "3333333333333333333333333333333333333333",
            &["a.txt".into()],
        )
        .unwrap_err();
        assert!(err.contains("算不出主干带来了什么"), "{err}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn subtract_read_range_removes_covered_shrinks_overlap_and_drops_heading() {
        let mut hunks = vec![
            FileHunk {
                start: 3,
                len: 2,
                removed: 1,
                heading: Some("A".into()),
            },
            FileHunk {
                start: 10,
                len: 6,
                removed: 0,
                heading: Some("B".into()),
            },
            FileHunk {
                start: 20,
                len: 0,
                removed: 3,
                heading: Some("C".into()),
            },
        ];
        assert!(!subtract_read_range(&mut hunks, 6, 9));
        assert!(subtract_read_range(&mut hunks, 1, 12));
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].start, 13);
        assert_eq!(hunks[0].len, 3);
        assert_eq!(
            where_text_for_file_hunks(&hunks),
            "第 13–15 行、第 20 行后删了 3 行，在「B」「C」下"
        );
        assert!(subtract_read_range(&mut hunks, 13, 25));
        assert!(hunks.is_empty());
    }
}
