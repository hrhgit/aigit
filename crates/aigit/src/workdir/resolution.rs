//! Extract conflict resolutions from a worktree without committing unrelated edits.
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

/// Keep original bytes between marker blocks. If a single edit straddles a
/// boundary Git cannot identify which part was meant for the commit.
fn resolve_blob(
    git: &Git,
    path: &str,
    marked: &str,
    resolved: &str,
    data: &BTreeMap<String, Vec<u8>>,
) -> Result<String> {
    let ambiguous = || {
        Error::new(
            "conflict",
            format!(
                "无法分开 {path} 的冲突解法和工作区修改，请先用 git 提交该文件要保留的解法，再运行 aigit sync。"
            ),
        )
    };
    let lines: Vec<_> = data[marked].split_inclusive(|b| *b == b'\n').collect();
    let new_lines: Vec<_> = data[resolved].split_inclusive(|b| *b == b'\n').collect();
    let regions = marker_regions(&lines);
    if regions.is_empty() {
        return Err(ambiguous());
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
            r.start <= old.start && old.end <= r.end && (!old.is_empty() || old.start < r.end)
        }) {
            if regions
                .iter()
                .any(|r| old.start < r.end && r.start < old.end)
            {
                return Err(ambiguous());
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

pub(super) fn resolved_tree(center: &Center, merged: Merge, work: &str) -> Result<String> {
    if merged.clean() {
        return Ok(merged.tree);
    }
    let mut editor = TreeEditor::new(&center.git);
    let mut ids = BTreeSet::new();
    let mut paths = Vec::new();
    for path in merged.conflicts {
        let file = |e| match e {
            Some(ExistingEntry::File {
                mode: mode @ (TreeMode::Blob | TreeMode::BlobExecutable),
                oid,
            }) => Some((mode, oid)),
            _ => None,
        };
        let marked = file(editor.lookup(&merged.tree, path.as_bytes())?);
        let resolved = file(editor.lookup(work, path.as_bytes())?);
        let (Some((mode, marked)), Some((_, resolved))) = (marked, resolved) else {
            return err(
                "conflict",
                format!("请用 git 提交 {path} 的删除、改名或类型冲突解法，再运行 aigit sync。"),
            );
        };
        ids.insert(marked.clone());
        ids.insert(resolved.clone());
        paths.push((path, mode, marked, resolved));
    }
    let data = blobs(&center.git, &ids)?;
    let mut edits = Vec::new();
    for (path, mode, marked, resolved) in paths {
        let oid = resolve_blob(&center.git, &path, &marked, &resolved, &data)?;
        edits.push((path.into_bytes(), TreeEdit::Set { mode, oid }));
    }
    editor.apply(&merged.tree, &edits)
}
