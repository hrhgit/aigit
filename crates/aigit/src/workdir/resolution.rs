//! Extract separable conflict edits, taking the full resolved path when necessary.
use crate::center::Center;
use aigit_core::error::{Error, Result, err};
use aigit_core::{ExistingEntry, Git, Merge, TreeEdit, TreeEditor, TreeMode};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

fn malformed() -> Error {
    Error::new("git", "git 的对象或差异记录不完整")
}

/// Read all blobs in one process. Sizes and content are byte-oriented.
fn blobs(git: &Git, ids: &BTreeSet<String>) -> Result<BTreeMap<String, Vec<u8>>> {
    let query = ids.iter().map(|id| format!("{id}\n")).collect::<String>();
    let out = git.exec_bytes(&["cat-file", "--batch"], &[], Some(query.as_bytes()))?;
    if out.code != 0 {
        return err("git", out.stderr);
    }
    let mut data = out.stdout.as_slice();
    let mut found = BTreeMap::new();
    for id in ids {
        let end = data
            .iter()
            .position(|b| *b == b'\n')
            .ok_or_else(malformed)?;
        let header = std::str::from_utf8(&data[..end]).map_err(|_| malformed())?;
        let length: usize = header
            .strip_prefix(&format!("{id} blob "))
            .and_then(|n| n.parse().ok())
            .ok_or_else(malformed)?;
        let (bytes, rest) = data[end + 1..]
            .split_at_checked(length)
            .ok_or_else(malformed)?;
        data = rest.strip_prefix(b"\n").ok_or_else(malformed)?;
        found.insert(id.clone(), bytes.to_vec());
    }
    Ok(found)
}

fn line_range(field: &str) -> Option<Range<usize>> {
    let (start, count) = field.split_once(',').unwrap_or((field, "1"));
    let count: usize = count.parse().ok()?;
    let start: usize = start.parse().ok()?;
    let index = if count == 0 {
        start
    } else {
        start.checked_sub(1)?
    };
    Some(index..index.checked_add(count)?)
}

fn marker_regions(lines: &[&[u8]]) -> Vec<Range<usize>> {
    let mut regions = Vec::new();
    let mut start = None;
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with(b"<<<<<<< ") {
            start = Some(i);
        }
        if line.starts_with(b">>>>>>> ")
            && let Some(lo) = start.take()
        {
            regions.push(lo..i + 1);
        }
    }
    regions
}

/// Keep only edits inside marker blocks when they can be separated. Binary
/// content and edits crossing a block boundary take the whole resolved file.
fn resolve_blob(
    git: &Git,
    marked: &str,
    resolved: &str,
    data: &BTreeMap<String, Vec<u8>>,
) -> Result<String> {
    let lines: Vec<_> = data[marked].split_inclusive(|b| *b == b'\n').collect();
    let new_lines: Vec<_> = data[resolved].split_inclusive(|b| *b == b'\n').collect();
    let regions = marker_regions(&lines);
    if regions.is_empty() || data[marked].contains(&0) || data[resolved].contains(&0) {
        return Ok(resolved.to_string());
    }
    let diff = git.exec_bytes(
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--text",
            "--no-color",
            "--unified=0",
            "--inter-hunk-context=0",
            marked,
            resolved,
        ],
        &[],
        None,
    )?;
    if diff.code != 0 {
        return err("git", diff.stderr);
    }
    let mut output = Vec::new();
    let mut cursor = 0;
    for header in diff
        .stdout
        .split(|b| *b == b'\n')
        .filter_map(|l| l.strip_prefix(b"@@ -"))
    {
        let header = header.split(|b| *b == b'@').next().ok_or_else(malformed)?;
        let (old, new) = std::str::from_utf8(header)
            .map_err(|_| malformed())?
            .trim()
            .split_once(" +")
            .ok_or_else(malformed)?;
        let old = line_range(old).ok_or_else(malformed)?;
        let new = line_range(new).ok_or_else(malformed)?;
        if !regions.iter().any(|r| {
            r.start <= old.start
                && old.end <= r.end
                && (!old.is_empty() || (r.start < old.start && old.start < r.end))
        }) {
            if regions
                .iter()
                .any(|r| old.start < r.end && r.start < old.end)
            {
                return Ok(resolved.to_string());
            }
            continue;
        }
        for line in lines.get(cursor..old.start).ok_or_else(malformed)? {
            output.extend_from_slice(line);
        }
        for line in new_lines.get(new).ok_or_else(malformed)? {
            output.extend_from_slice(line);
        }
        cursor = old.end;
    }
    for line in &lines[cursor..] {
        output.extend_from_slice(line);
    }
    git.write_blob_bytes(&output)
}

/// Expand `merge-tree`'s `<path>~<object>` directory/file collision entries so
/// both the relocated file and the colliding directory root are replaced together.
fn expand_conflicts(
    editor: &mut TreeEditor<'_>,
    tree: &str,
    raw: Vec<String>,
) -> Result<BTreeSet<String>> {
    let mut conflicts: BTreeSet<_> = raw.into_iter().collect();
    let mut roots = BTreeSet::new();
    for path in &conflicts {
        if let Some((root, suffix)) = path.rsplit_once('~')
            && suffix.len() >= 7
            && suffix.bytes().all(|b| b.is_ascii_hexdigit())
            && matches!(
                editor.lookup(tree, root.as_bytes())?,
                Some(ExistingEntry::Dir { .. })
            )
        {
            roots.insert(root.to_owned());
        }
    }
    conflicts.retain(|p| !p.match_indices('/').any(|(i, _)| roots.contains(&p[..i])));
    conflicts.extend(roots);
    Ok(conflicts)
}

fn entry_edit(
    center: &Center,
    editor: &mut TreeEditor<'_>,
    entry: Option<ExistingEntry>,
) -> Result<TreeEdit> {
    Ok(match entry {
        Some(ExistingEntry::File { mode, oid }) => TreeEdit::Set { mode, oid },
        Some(ExistingEntry::Dir { oid }) => {
            let mut entries = Vec::new();
            for p in center.git.changed_paths(&center.git.empty_tree()?, &oid)? {
                if let Some(ExistingEntry::File { mode, oid }) =
                    editor.lookup(&oid, p.as_bytes())?
                {
                    entries.push((p.into_bytes(), mode, oid));
                }
            }
            TreeEdit::ReplaceDir(entries)
        }
        None => TreeEdit::Remove,
    })
}

/// Keep every cleanly merged path in `merged.tree` and revert only conflicting
/// paths (including relocated dir/file collisions) back to `fallback`.
pub(super) fn keep_clean_paths(center: &Center, merged: Merge, fallback: &str) -> Result<String> {
    if merged.clean() {
        return Ok(merged.tree);
    }
    let mut editor = TreeEditor::new(&center.git);
    let conflicts = expand_conflicts(&mut editor, &merged.tree, merged.conflicts)?;
    let mut edits = Vec::new();
    for path in conflicts {
        let entry = editor.lookup(fallback, path.as_bytes())?;
        let edit = entry_edit(center, &mut editor, entry)?;
        edits.push((path.into_bytes(), edit));
    }
    editor.apply(&merged.tree, &edits)
}

pub(super) fn resolved_tree(center: &Center, merged: Merge, work: &str) -> Result<String> {
    if merged.clean() {
        return Ok(merged.tree);
    }
    let mut editor = TreeEditor::new(&center.git);
    let mut ids = BTreeSet::new();
    let mut edits = Vec::new();
    let mut paths = Vec::new();
    let conflicts = expand_conflicts(&mut editor, &merged.tree, merged.conflicts)?;
    for path in conflicts {
        let file = |e| match e {
            Some(ExistingEntry::File {
                mode: mode @ (TreeMode::Blob | TreeMode::BlobExecutable),
                oid,
            }) => Some((mode, oid)),
            _ => None,
        };
        let marked = file(editor.lookup(&merged.tree, path.as_bytes())?);
        let entry = editor.lookup(work, path.as_bytes())?;
        let resolved = file(entry.clone());
        let (Some((_, marked)), Some((mode, resolved))) = (marked, resolved) else {
            let edit = entry_edit(center, &mut editor, entry)?;
            edits.push((path.into_bytes(), edit));
            continue;
        };
        ids.insert(marked.clone());
        ids.insert(resolved.clone());
        paths.push((path, mode, marked, resolved));
    }
    if paths.is_empty() {
        return editor.apply(&merged.tree, &edits);
    }
    let data = blobs(&center.git, &ids)?;
    for (path, mode, marked, resolved) in paths {
        let oid = resolve_blob(&center.git, &marked, &resolved, &data)?;
        edits.push((path.into_bytes(), TreeEdit::Set { mode, oid }));
    }
    editor.apply(&merged.tree, &edits)
}

/// Undo paths touched by `step_from -> step_to` whose current tree entry still
/// equals `step_to`, restoring them to `head_tree` without disturbing edits the
/// user made after an interrupted write (W05).
pub(super) fn restore_matching_paths(
    center: &Center,
    now: &str,
    step_from: &str,
    step_to: &str,
    head_tree: &str,
) -> Result<String> {
    if step_from == step_to {
        return Ok(now.to_string());
    }
    let touched = center.git.changed_paths(step_from, step_to)?;
    if touched.is_empty() {
        return Ok(now.to_string());
    }
    let mut editor = TreeEditor::new(&center.git);
    let mut removals = Vec::new();
    let mut sets = Vec::new();
    for path in touched {
        let now_entry = editor.lookup(now, path.as_bytes())?;
        let to_entry = editor.lookup(step_to, path.as_bytes())?;
        if now_entry != to_entry {
            continue;
        }
        let head_entry = editor.lookup(head_tree, path.as_bytes())?;
        if now_entry == head_entry {
            continue;
        }
        match head_entry {
            None => removals.push((path.into_bytes(), TreeEdit::Remove)),
            Some(ExistingEntry::File { mode, oid }) => {
                sets.push((path.into_bytes(), TreeEdit::Set { mode, oid }));
            }
            Some(ExistingEntry::Dir { .. }) => {}
        }
    }
    let after_rm = editor.apply(now, &removals)?;
    let mut safe_sets = Vec::new();
    for (path, edit) in sets {
        let collides = match editor.lookup(&after_rm, &path)? {
            Some(ExistingEntry::Dir { .. }) => true,
            _ => path
                .iter()
                .enumerate()
                .filter(|&(_, &b)| b == b'/')
                .any(|(i, _)| {
                    matches!(
                        editor.lookup(&after_rm, &path[..i]).ok().flatten(),
                        Some(ExistingEntry::File { .. })
                    )
                }),
        };
        if !collides {
            safe_sets.push((path, edit));
        }
    }
    editor.apply(&after_rm, &safe_sets)
}
