//! Compatibility: git before 2.43 cannot be told which tree's
//! `.gitattributes` a merge goes by (`--attr-source`), and `merge-tree` in
//! the git directory reads none of them. Without this, a merge driver,
//! `-merge` or `binary` set in the repository would be passed over and a
//! conflict reported clean. So the tree's `.gitattributes` files are written
//! into one attributes file, after the global one, and given to git as
//! `core.attributesFile`: still under `info/attributes`, deeper directories
//! after shallower ones, as git ranks them.
//!
//! Delete this file, and its callers in `merge.rs`, when git 2.43 can be
//! required everywhere (docs/core/merge-check.md).
use super::Git;
use crate::error::{Result, err};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A written attributes file, removed when dropped.
pub(super) struct AttrsFile(PathBuf);

impl AttrsFile {
    pub(super) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for AttrsFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Git {
    /// The attributes file standing for `tree`'s `.gitattributes`, or none
    /// when it has no `.gitattributes` (then git reads the rest as usual).
    pub(super) fn attrs_file_for(&self, tree: &str) -> Result<Option<AttrsFile>> {
        let out = self.exec(&["ls-tree", "-r", "-z", "--name-only", tree], &[], None)?;
        if out.code != 0 {
            return err("git", format!("读树 {tree} 失败：{}", out.stderr.trim()));
        }
        let mut files: Vec<&str> = out
            .stdout
            .split('\0')
            .filter(|p| *p == ".gitattributes" || p.ends_with("/.gitattributes"))
            .collect();
        if files.is_empty() {
            return Ok(None);
        }
        files.sort_by_key(|p| (p.matches('/').count(), *p));
        let mut text = String::new();
        if let Some(global) = self
            .merge_policy(true)?
            .and_then(|p| p.global_attributes.clone())
        {
            match std::fs::read(&global) {
                Ok(bytes) => text.push_str(&String::from_utf8_lossy(&bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return err("git", format!("读 {} 失败：{e}", global.display())),
            }
            text.push('\n');
        }
        for path in files {
            let blob = self.exec(&["cat-file", "blob", &format!("{tree}:{path}")], &[], None)?;
            if blob.code != 0 {
                return err("git", format!("读 {path} 失败：{}", blob.stderr.trim()));
            }
            let dir = path.strip_suffix(".gitattributes").unwrap_or_default();
            text.push_str(&rebase_rules(dir.trim_end_matches('/'), &blob.stdout)?);
            text.push('\n');
        }
        let dir = self.common.join("aigit");
        std::fs::create_dir_all(&dir)
            .map_err(|e| crate::error::Error::new("io", format!("建 {}：{e}", dir.display())))?;
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let path = dir.join(format!("merge-attrs-{}-{n}", std::process::id()));
        std::fs::write(&path, text)
            .map_err(|e| crate::error::Error::new("io", format!("写 {}：{e}", path.display())))?;
        Ok(Some(AttrsFile(path)))
    }
}

/// The lines of `dir/.gitattributes` as they read from the top: a pattern
/// with a slash is relative to `dir`, one without matches a name anywhere
/// under it. Macros (`[attr]`) count only at the top, as in git. A quoted
/// pattern under a directory is not rewritten: refused, with the reason.
fn rebase_rules(dir: &str, text: &str) -> Result<String> {
    if dir.is_empty() {
        return Ok(text.to_string());
    }
    let mut out = String::new();
    for line in text.lines() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') || line.starts_with("[attr]") {
            continue;
        }
        if line.starts_with('"') {
            return err(
                "git",
                format!(
                    "git 2.43 以前合并时读不了 {dir}/.gitattributes 里带引号的模式，请升级 git"
                ),
            );
        }
        let (pattern, rest) = line.split_once([' ', '\t']).unwrap_or((line, ""));
        let pattern = match pattern.contains('/') {
            true => format!("{dir}/{}", pattern.trim_start_matches('/')),
            false => format!("{dir}/**/{pattern}"),
        };
        out.push_str(&format!("{pattern} {rest}\n"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::rebase_rules;

    #[test]
    fn rules_under_a_directory_read_from_the_top() {
        let text = "# c\n[attr]x -diff\n*.txt merge=union\n/a.bin -merge\nb/c binary\n";
        assert_eq!(
            rebase_rules("sub", text).unwrap(),
            "sub/**/*.txt merge=union\nsub/a.bin -merge\nsub/b/c binary\n"
        );
        assert_eq!(rebase_rules("", text).unwrap(), text);
        assert!(rebase_rules("sub", "\"a b\" -merge\n").is_err());
    }
}
