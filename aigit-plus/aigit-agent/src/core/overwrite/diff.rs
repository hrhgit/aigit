//! Which lines of main's modification to one file are gone from the file as
//! it is on disk now, worked out from git blobs and the real file.

use crate::core::caught_up_diff::{Hunk, where_text};
use crate::core::delivery::note::{Arrived, FileHunk};
use crate::core::place::Place;
use std::collections::HashSet;

/// One replaced stretch: 1-based position and text on both sides. A side
/// without lines names the line it comes after, like `git diff -U0`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::core) struct Edit {
    pub old_start: usize,
    pub old: Vec<String>,
    pub new_start: usize,
    pub new: Vec<String>,
}

/// What main brought in that the file no longer has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::core) struct Lost {
    /// Where, in the file as main had it. Empty: the file as a whole.
    pub hunks: Vec<Hunk>,
    /// Lines main added that are gone.
    pub added: Vec<String>,
    /// Lines main removed that are back.
    pub removed: Vec<String>,
    /// Both, in file order, marked `+` and `-`.
    pub shown: Vec<String>,
}

impl Lost {
    pub fn spot(&self) -> String {
        if self.hunks.is_empty() {
            "整个文件".into()
        } else {
            where_text(&self.hunks, &[])
        }
    }

    /// Whether `edit`, made by one commit on main, brought any of this in.
    pub fn came_with(&self, edit: &Edit) -> bool {
        let any = |lost: &[String], made: &[String]| {
            lost.iter()
                .any(|line| made.iter().any(|m| m.trim() == line.trim()))
        };
        any(&self.added, &edit.new) || any(&self.removed, &edit.old)
    }
}

const DIFF: [&str; 7] = [
    "diff",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--inter-hunk-context=0",
    "-U0",
    "--no-renames",
];

fn diff(place: &Place, tail: &[&str]) -> Result<Vec<Edit>, String> {
    let mut args = DIFF.to_vec();
    args.extend(tail);
    place.git(&args).map(|text| edits_in(&text))
}

/// The hunks of a `-U0` patch, without its headers.
pub(in crate::core) fn edits_in(patch: &str) -> Vec<Edit> {
    let mut edits: Vec<Edit> = Vec::new();
    // Lines each side of the current hunk still has to give. Counting them
    // keeps a removed line that reads `-- x` apart from a file header.
    let (mut old, mut new) = (0usize, 0usize);
    for line in patch.split('\n') {
        if old + new == 0 {
            if let Some((o, n)) = hunk_header(line) {
                (old, new) = (o.1, n.1);
                edits.push(Edit {
                    old_start: o.0,
                    new_start: n.0,
                    ..Edit::default()
                });
            }
            continue;
        }
        let Some(edit) = edits.last_mut() else {
            continue;
        };
        if let Some(text) = line.strip_prefix('-').filter(|_| old > 0) {
            edit.old.push(text.to_owned());
            old -= 1;
        } else if let Some(text) = line.strip_prefix('+').filter(|_| new > 0) {
            edit.new.push(text.to_owned());
            new -= 1;
        }
    }
    edits
}

fn hunk_header(line: &str) -> Option<((usize, usize), (usize, usize))> {
    let (old, rest) = line.strip_prefix("@@ -")?.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let range = |text: &str| match text.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((text.parse().ok()?, 1)),
    };
    Some((range(old)?, range(new)?))
}

fn is_blob(oid: &str) -> bool {
    !oid.is_empty() && oid.bytes().any(|b| b != b'0')
}

fn blob_lines(place: &Place, oid: &str) -> Result<Vec<String>, String> {
    let text = place.git(&["cat-file", "blob", oid])?;
    Ok(text.lines().map(str::to_owned).collect())
}

/// `Ok(None)`: everything unread that main brought in is still in the file.
/// `unread` limits it to the stretches the agent had not read (empty: all).
pub(in crate::core) fn lost(
    place: &Place,
    path: &str,
    arrived: &Arrived,
    unread: &[FileHunk],
) -> Result<Option<Lost>, String> {
    if arrived.old == arrived.new {
        return Ok(None);
    }
    if !is_blob(&arrived.new) {
        return Err(format!("主干删掉了 {path}，没有可以比的内容"));
    }
    let on_disk = std::fs::symlink_metadata(place.root.join(path)).is_ok();
    let main = if is_blob(&arrived.old) {
        diff(place, &[&arrived.old, &arrived.new])?
    } else {
        vec![Edit {
            new_start: 1,
            new: blob_lines(place, &arrived.new)?,
            ..Edit::default()
        }]
    };
    if main.is_empty() {
        // Binary: only the file as a whole can be compared.
        let same = on_disk && place.git(&["hash-object", "--", path])?.trim() == arrived.new;
        return Ok((!same).then(Lost::default));
    }
    let since_main = if on_disk {
        diff(place, &[&arrived.new, "--", path])?
    } else {
        vec![Edit {
            old_start: 1,
            old: blob_lines(place, &arrived.new)?,
            ..Edit::default()
        }]
    };
    if since_main.is_empty() {
        return Ok(None);
    }
    // Lines the file has on top of what the agent had read. Main's lines
    // moved elsewhere or indented differently are among them: not lost.
    let since_read = if !on_disk {
        Vec::new()
    } else if is_blob(&arrived.old) {
        diff(place, &[&arrived.old, "--", path])?
    } else {
        since_main.clone()
    };
    let found = compare(&main, &since_main, &since_read, unread);
    Ok((!found.shown.is_empty()).then_some(found))
}

fn compare(main: &[Edit], since_main: &[Edit], since_read: &[Edit], unread: &[FileHunk]) -> Lost {
    let kept: HashSet<&str> = since_read
        .iter()
        .flat_map(|e| e.new.iter().map(|l| l.trim()))
        .collect();
    let mut lost = Lost::default();
    for edit in main {
        if edit.new.is_empty() {
            compare_removal(edit, since_main, unread, &mut lost);
        } else {
            compare_addition(edit, since_main, &kept, unread, &mut lost);
        }
    }
    lost
}

fn compare_addition(
    edit: &Edit,
    since_main: &[Edit],
    kept: &HashSet<&str>,
    unread: &[FileHunk],
    lost: &mut Lost,
) {
    let end = edit.new_start + edit.new.len();
    let unread_line =
        |n: usize| unread.is_empty() || unread.iter().any(|u| n >= u.start && n < u.start + u.len);
    let gone: Vec<(usize, &String)> = since_main
        .iter()
        .flat_map(|e| e.old.iter().enumerate().map(|(i, l)| (e.old_start + i, l)))
        .filter(|(n, line)| {
            (edit.new_start..end).contains(n)
                && unread_line(*n)
                && !line.trim().is_empty()
                && !kept.contains(line.trim())
        })
        .collect();
    let (Some((first, _)), Some((last, _))) = (gone.first(), gone.last()) else {
        return;
    };
    lost.hunks.push(Hunk {
        start: *first,
        len: last - first + 1,
        removed: 0,
    });
    for (_, line) in gone {
        lost.shown.push(format!("+{line}"));
        lost.added.push(line.clone());
    }
}

fn compare_removal(edit: &Edit, since_main: &[Edit], unread: &[FileHunk], lost: &mut Lost) {
    let at = edit.new_start;
    if !unread.is_empty()
        && !unread
            .iter()
            .any(|u| u.len == 0 && u.start.abs_diff(at) <= 1)
    {
        return;
    }
    let removed: HashSet<&str> = edit.old.iter().map(|l| l.trim()).collect();
    let back: Vec<&String> = since_main
        .iter()
        .filter(|e| {
            let last = e.old_start + e.old.len().saturating_sub(1);
            e.old_start <= at + 1 && last >= at
        })
        .flat_map(|e| &e.new)
        .filter(|l| !l.trim().is_empty() && removed.contains(l.trim()))
        .collect();
    if back.is_empty() {
        return;
    }
    lost.hunks.push(Hunk {
        start: at,
        len: 0,
        removed: back.len(),
    });
    for line in back {
        lost.shown.push(format!("-{line}"));
        lost.removed.push(line.clone());
    }
}

#[cfg(test)]
#[path = "diff_tests.rs"]
mod tests;
