//! Whether a merge driver did its work, read from what it left behind.
//!
//! Git calls a file conflicted when its driver exits with 1 to 128 and keeps
//! whatever the driver left: a program that was not found (127) leaves our
//! side as it was, with nothing of theirs and no markers. That is not a
//! merge, so the answer is taken from the merged file and not from git's word.
use super::Git;
use super::merge::{Merge, MergeAsk};
use super::tree_edit::{ExistingEntry, TreeEditor, TreeMode};
use crate::error::{Result, err};

impl Git {
    /// Refuse a merge in which a driver left a conflicted text file exactly as
    /// it is on our side though both sides changed it.
    pub(super) fn verify_drivers(&self, ask: &MergeAsk, merged: Merge) -> Result<Merge> {
        if merged.clean() || !self.merge_policy(true)?.is_some_and(|p| p.custom_driver) {
            return Ok(merged);
        }
        let mut editor = TreeEditor::new(self);
        let mut untouched = vec![];
        for path in &merged.conflicts {
            let mut blob = |tree: &str| -> Result<Option<String>> {
                Ok(match editor.lookup(tree, path.as_bytes())? {
                    Some(ExistingEntry::File {
                        mode: TreeMode::Blob | TreeMode::BlobExecutable,
                        oid,
                    }) => Some(oid),
                    _ => None,
                })
            };
            let (Some(ours), Some(theirs)) = (blob(&ask.ours)?, blob(&ask.theirs)?) else {
                continue;
            };
            if ours == theirs || blob(&merged.tree)?.as_ref() != Some(&ours) {
                continue;
            }
            let base = blob(&ask.base)?;
            if base.as_ref().is_some_and(|b| *b == ours || *b == theirs) {
                continue;
            }
            // Git has no lines to mark in a binary file and leaves ours itself.
            let mut text = true;
            for oid in [Some(&ours), Some(&theirs), base.as_ref()]
                .into_iter()
                .flatten()
            {
                text &= !self.blob_bytes(oid)?.contains(&0);
            }
            if text {
                untouched.push(path.as_str());
            }
        }
        let failed = self.driven(&ask.attrs, &untouched)?;
        if failed.is_empty() {
            return Ok(merged);
        }
        err(
            "merge_driver",
            format!(
                "合并程序没有跑成，这些文件没有合并，内容原样未动：{}。确认 git 配置 merge.*.driver 里的程序找得到、能运行，再试一次",
                failed.join("、")
            ),
        )
    }

    /// Those of `paths` that a driver merges: not marked `-merge` or `binary`,
    /// which ask git to leave our side alone.
    fn driven(&self, attrs: &str, paths: &[&str]) -> Result<Vec<String>> {
        if paths.is_empty() {
            return Ok(vec![]);
        }
        let source = format!("--attr-source={attrs}");
        // Asked in the shared git directory like the merge itself; as a bare
        // repository, or `check-attr` wants a work tree there.
        let mut args = vec!["--bare", source.as_str()];
        args.extend(["check-attr", "-z", "merge", "--"]);
        args.extend(paths);
        let out = self.at(&self.common).exec(&args, &[], None)?;
        if out.code != 0 {
            return err("git", format!("读不了合并属性：{}", out.stderr.trim()));
        }
        // Per path: the path, the attribute, its value.
        let fields: Vec<&str> = out.stdout.split('\0').collect();
        Ok(fields
            .as_chunks()
            .0
            .iter()
            .filter(|[_, _, value]| !matches!(*value, "unset" | "binary"))
            .map(|[path, _, _]| path.to_string())
            .collect())
    }

    fn blob_bytes(&self, oid: &str) -> Result<Vec<u8>> {
        let out = self.exec_bytes(&["cat-file", "blob", oid], &[], None)?;
        if out.code != 0 {
            return err("git", format!("读不了文件内容：{}", out.stderr.trim()));
        }
        Ok(out.stdout)
    }
}
