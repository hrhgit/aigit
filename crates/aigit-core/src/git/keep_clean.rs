//! Keep a merge's clean paths and take only its conflicting paths from
//! another tree, for "put these changes onto that base, file by file".
use super::tree_edit::{ExistingEntry, TreeEdit, TreeEditor};
use super::{Git, Merge};
use crate::error::Result;
use std::collections::BTreeSet;

/// Expand `merge-tree`'s `<path>~<object>` directory/file collision entries so
/// both the relocated file and the colliding directory root are replaced together.
pub fn expand_conflicts(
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

/// The edit that makes a path what `entry` is (a file, a whole directory, or nothing).
pub fn entry_edit(
    git: &Git,
    editor: &mut TreeEditor<'_>,
    entry: Option<ExistingEntry>,
) -> Result<TreeEdit> {
    Ok(match entry {
        Some(ExistingEntry::File { mode, oid }) => TreeEdit::Set { mode, oid },
        Some(ExistingEntry::Dir { oid }) => {
            let mut entries = Vec::new();
            for p in git.changed_paths(&git.empty_tree()?, &oid)? {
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

impl Git {
    /// Keep every cleanly merged path in `merged.tree` and take only the
    /// conflicting paths (including relocated dir/file collisions) from `fallback`.
    pub fn keep_clean_paths(&self, merged: Merge, fallback: &str) -> Result<String> {
        if merged.clean() {
            return Ok(merged.tree);
        }
        let mut editor = TreeEditor::new(self);
        let conflicts = expand_conflicts(&mut editor, &merged.tree, merged.conflicts)?;
        let mut edits = Vec::new();
        for path in conflicts {
            let entry = editor.lookup(fallback, path.as_bytes())?;
            let edit = entry_edit(self, &mut editor, entry)?;
            edits.push((path.into_bytes(), edit));
        }
        editor.apply(&merged.tree, &edits)
    }
}
