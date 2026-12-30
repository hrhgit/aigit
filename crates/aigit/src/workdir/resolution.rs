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
pub(super) fn blobs(git: &Git, ids: &BTreeSet<String>) -> Result<BTreeMap<String, Vec<u8>>> {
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

/// If `path` has `merge-ort`'s file/dir or type-collision suffix
/// `<root>~<7+ hex>` or `<root>~<7+ hex>_<digits>`, return `<root>`.
pub(super) fn collision_root(path: &str) -> Option<&str> {
    let (root, suffix) = path.rsplit_once('~')?;
    if root.is_empty() {
        return None;
    }
    let hex = match suffix.rsplit_once('_') {
        Some((h, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => suffix,
    };
    (hex.len() >= 7 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(root)
}

/// Whether `path` is a genuine `merge-ort` relocated collision sidecar (not a
/// pre-existing file literally named `<dir>~<7+ hex>`): `merge-ort`'s
/// `unique_path` guarantees the relocated name does not exist in either input.
pub(super) fn is_relocated_sidecar<'a>(
    editor: &mut TreeEditor<'_>,
    ours_tree: &str,
    theirs_tree: &str,
    path: &'a str,
) -> Result<Option<&'a str>> {
    let Some(root) = collision_root(path) else {
        return Ok(None);
    };
    if editor.lookup(ours_tree, path.as_bytes())?.is_some()
        || editor.lookup(theirs_tree, path.as_bytes())?.is_some()
    {
        return Ok(None);
    }
    Ok(Some(root))
}

/// Expand `merge-tree`'s `<path>~<object>` directory/file collision entries so
/// both the relocated file and the colliding directory root are replaced together.
fn expand_conflicts(
    editor: &mut TreeEditor<'_>,
    tree: &str,
    ours_tree: &str,
    theirs_tree: &str,
    raw: Vec<String>,
) -> Result<BTreeSet<String>> {
    let mut conflicts: BTreeSet<_> = raw.into_iter().collect();
    let mut roots = BTreeSet::new();
    for path in &conflicts {
        if let Some(root) = is_relocated_sidecar(editor, ours_tree, theirs_tree, path)?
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

/// Recursively list every file/symlink/submodule entry under `tree_oid` as raw
/// byte paths so untouched non-UTF-8 files inside a directory never fail with `path`.
fn list_tree_files(git: &Git, tree_oid: &str) -> Result<Vec<(Vec<u8>, TreeMode, String)>> {
    let out = git.exec_bytes(&["ls-tree", "-r", "-z", tree_oid], &[], None)?;
    if out.code != 0 {
        return err("git", format!("git ls-tree 失败：{}", out.stderr.trim()));
    }
    let mut entries = Vec::new();
    for rec in out.stdout.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let Some(tab) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let Ok(meta) = std::str::from_utf8(&rec[..tab]) else {
            continue;
        };
        let mut fields = meta.split(' ');
        let (Some(mode_s), Some(_kind), Some(oid)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if let Some(mode) = tree_mode_from_octal(mode_s) {
            entries.push((rec[tab + 1..].to_vec(), mode, oid.to_string()));
        }
    }
    Ok(entries)
}

fn entry_edit(center: &Center, entry: Option<ExistingEntry>) -> Result<TreeEdit> {
    Ok(match entry {
        Some(ExistingEntry::File { mode, oid }) => TreeEdit::Set { mode, oid },
        Some(ExistingEntry::Dir { oid }) => {
            TreeEdit::ReplaceDir(list_tree_files(&center.git, &oid)?)
        }
        None => TreeEdit::Remove,
    })
}

/// Keep every cleanly merged path in `merged.tree` and revert only conflicting
/// paths (including relocated dir/file collisions) back to `fallback`.
pub(super) fn keep_clean_paths(
    center: &Center,
    merged: Merge,
    ours_tree: &str,
    theirs_tree: &str,
    fallback: &str,
) -> Result<String> {
    if merged.clean() {
        return Ok(merged.tree);
    }
    if merged.conflicts.iter().any(|p| p == ".") {
        return Ok(fallback.to_string());
    }
    let mut editor = TreeEditor::new(&center.git);
    let conflicts = expand_conflicts(
        &mut editor,
        &merged.tree,
        ours_tree,
        theirs_tree,
        merged.conflicts,
    )?;
    let mut edits = Vec::new();
    for path in conflicts {
        let entry = editor.lookup(fallback, path.as_bytes())?;
        let edit = entry_edit(center, entry)?;
        edits.push((path.into_bytes(), edit));
    }
    editor.apply(&merged.tree, &edits)
}

pub(super) fn resolved_tree(
    center: &Center,
    merged: Merge,
    ours_tree: &str,
    theirs_tree: &str,
    work: &str,
) -> Result<String> {
    if merged.clean() {
        return Ok(merged.tree);
    }
    if merged.conflicts.iter().any(|p| p == ".") {
        return Ok(work.to_string());
    }
    let mut editor = TreeEditor::new(&center.git);
    let mut ids = BTreeSet::new();
    let mut edits = Vec::new();
    let mut paths = Vec::new();
    let conflicts = expand_conflicts(
        &mut editor,
        &merged.tree,
        ours_tree,
        theirs_tree,
        merged.conflicts,
    )?;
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
            let edit = entry_edit(center, entry)?;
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

fn tree_mode_from_octal(mode: &str) -> Option<TreeMode> {
    match mode {
        "100644" => Some(TreeMode::Blob),
        "100755" => Some(TreeMode::BlobExecutable),
        "120000" => Some(TreeMode::Link),
        "160000" => Some(TreeMode::Commit),
        _ => None,
    }
}

fn file_entry_as_index(entry: Option<ExistingEntry>) -> Option<super::write::IndexEntry> {
    match entry {
        Some(ExistingEntry::File { mode, oid }) => {
            let mode = match mode {
                TreeMode::Blob => "100644",
                TreeMode::BlobExecutable => "100755",
                TreeMode::Link => "120000",
                TreeMode::Commit => "160000",
            };
            Some(super::write::IndexEntry {
                mode: mode.to_string(),
                oid,
            })
        }
        Some(ExistingEntry::Dir { .. }) | None => None,
    }
}

/// Apply file-level removals first, then file-level sets that do not collide
/// with surviving files/directories in the resulting tree.
fn apply_file_edits(
    editor: &mut TreeEditor<'_>,
    base_tree: &str,
    removals: &[(Vec<u8>, TreeEdit)],
    sets: Vec<(Vec<u8>, TreeEdit)>,
) -> Result<String> {
    let after_rm = editor.apply(base_tree, removals)?;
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

/// Build a per-file base tree for replaying a commit (`parent_tree -> commit_tree`)
/// when the kernel raised the effective base to `eff_base`:
/// - paths untouched by the commit keep `commit_tree` (= `parent_tree`), so an
///   uncommitted own landing on an untouched file is never mistaken for a revert;
/// - paths touched by the commit take `eff_base` so edits continuing an own
///   landing merge cleanly against later trunk changes.
pub(crate) fn scoped_effective_base(
    center: &Center,
    parent_tree: &str,
    commit_tree: &str,
    eff_base: &str,
) -> Result<String> {
    if eff_base == parent_tree {
        return Ok(eff_base.to_string());
    }
    let touched: BTreeSet<Vec<u8>> =
        super::write::diff_tree_entries(&center.git, parent_tree, commit_tree)?
            .into_iter()
            .map(|e| e.path)
            .collect();
    if touched.is_empty() {
        return Ok(parent_tree.to_string());
    }
    let eff_diffs = super::write::diff_tree_entries(&center.git, parent_tree, eff_base)?;
    let mut removals = Vec::new();
    let mut sets = Vec::new();
    let mut all_eff_touched = true;
    for diff in eff_diffs {
        if !touched.contains(&diff.path) {
            all_eff_touched = false;
            continue;
        }
        match diff.dst {
            None => removals.push((diff.path, TreeEdit::Remove)),
            Some(entry) => {
                if let Some(mode) = tree_mode_from_octal(&entry.mode) {
                    sets.push((
                        diff.path,
                        TreeEdit::Set {
                            mode,
                            oid: entry.oid,
                        },
                    ));
                }
            }
        }
    }
    if all_eff_touched {
        return Ok(eff_base.to_string());
    }
    if removals.is_empty() && sets.is_empty() {
        return Ok(parent_tree.to_string());
    }
    let mut editor = TreeEditor::new(&center.git);
    apply_file_edits(&mut editor, parent_tree, &removals, sets)
}

/// Undo file-level changes between `step_from` and `step_to` (`diff-tree -r`):
/// restore paths still at their target entry (including deletion), plus any
/// partial writes the caller has identified and backed up. Delete before
/// writing so file/directory swaps preserve other paths.
pub(super) fn rollback_tree(
    center: &Center,
    now: &str,
    step_from: &str,
    step_to: &str,
    mut partial: impl FnMut(&[u8], &super::write::IndexEntry, &super::write::IndexEntry) -> Result<bool>,
) -> Result<String> {
    if step_from == step_to {
        return Ok(now.to_string());
    }
    let diffs = super::write::diff_tree_entries(&center.git, step_from, step_to)?;
    if diffs.is_empty() {
        return Ok(now.to_string());
    }
    let mut editor = TreeEditor::new(&center.git);
    let mut removals = Vec::new();
    let mut sets = Vec::new();
    for diff in diffs {
        let now_file = file_entry_as_index(editor.lookup(now, &diff.path)?);
        if now_file == diff.src {
            continue;
        }
        if now_file != diff.dst {
            let (Some(current), Some(target)) = (&now_file, &diff.dst) else {
                continue;
            };
            if !partial(&diff.path, current, target)? {
                continue;
            }
        }
        match diff.src {
            None => removals.push((diff.path, TreeEdit::Remove)),
            Some(entry) => {
                if let Some(mode) = tree_mode_from_octal(&entry.mode) {
                    sets.push((
                        diff.path,
                        TreeEdit::Set {
                            mode,
                            oid: entry.oid,
                        },
                    ));
                }
            }
        }
    }
    apply_file_edits(&mut editor, now, &removals, sets)
}

#[cfg(test)]
mod tests {
    use super::collision_root;

    #[test]
    fn collision_root_handles_hex_and_numbered_sidecars() {
        assert_eq!(collision_root("d~1234567"), Some("d"));
        assert_eq!(collision_root("a/b~abcdef012345"), Some("a/b"));
        assert_eq!(collision_root("d~1234567_0"), Some("d"));
        assert_eq!(collision_root("sub/d~deadbeef_42"), Some("sub/d"));
        assert_eq!(collision_root("d~123456"), None);
        assert_eq!(collision_root("~1234567"), None);
        assert_eq!(collision_root("d~1234567_"), None);
        assert_eq!(collision_root("d~1234567_abc"), None);
        assert_eq!(collision_root("d~zzzzzzz"), None);
        assert_eq!(collision_root("plain.txt"), None);
    }
}
