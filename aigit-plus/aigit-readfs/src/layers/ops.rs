//! 层的目录结构变更与合并列举：`remove`、`rename`、`exchange`、`link`、`list`（从 `layers/mod.rs` 拆出，C15）。

use super::copy_up::{copy_up_tree_unlocked, copy_up_unlocked, ensure_parent_dir_unlocked};
use super::{Cow, Layers};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::DirEntry;
use std::io::{ErrorKind, Result};
use std::path::Path;

impl Layers {
    /// 删文件（或符号链接等不是目录的）。
    pub fn remove_file(&self, rel: &Path) -> Result<()> {
        self.remove(rel, false)
    }

    /// 删空目录：合起来看不空就报不空。
    pub fn remove_dir(&self, rel: &Path) -> Result<()> {
        self.remove(rel, true)
    }

    fn remove(&self, rel: &Path, dir: bool) -> Result<()> {
        let up = self.upper(rel);
        let rm = |p: &Path| {
            if dir {
                std::fs::remove_dir(p)
            } else {
                std::fs::remove_file(p)
            }
        };
        let Some(cow) = &self.cow else {
            return rm(&up);
        };
        let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        let (_, meta, _) = self.locate_unlocked(cow, rel)?;
        if dir && !meta.is_dir() {
            return Err(ErrorKind::NotADirectory.into());
        }
        if !dir && meta.is_dir() {
            return Err(ErrorKind::IsADirectory.into());
        }
        if dir && !self.list_unlocked(cow, rel)?.is_empty() {
            return Err(ErrorKind::DirectoryNotEmpty.into());
        }
        if self.lower_unlocked(cow, rel).is_some() {
            cow.whiteouts.add(rel)?;
        }
        match rm(&up) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// 执行改名或对调（`RENAME_EXCHANGE`）。
    pub fn rename(
        &self,
        from: &Path,
        to: &Path,
        noreplace: bool,
        exchange: bool,
        do_rename: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<bool> {
        let Some(cow) = &self.cow else {
            do_rename(&self.upper(from), &self.upper(to))?;
            return Ok(from != to);
        };
        let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        if exchange {
            self.exchange_cow(cow, from, to, do_rename)
        } else {
            self.rename_cow(cow, from, to, noreplace, do_rename)
        }
    }

    fn rename_cow(
        &self,
        cow: &Cow,
        from: &Path,
        to: &Path,
        noreplace: bool,
        do_rename: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<bool> {
        let (_, from_meta, _) = self.locate_unlocked(cow, from)?;
        if from == to {
            return Ok(false);
        }
        if to.starts_with(from) {
            return Err(ErrorKind::InvalidInput.into());
        }
        if let Some(parent) = to.parent()
            && !parent.as_os_str().is_empty()
        {
            let (_, pmeta, _) = self.locate_unlocked(cow, parent)?;
            if !pmeta.is_dir() {
                return Err(ErrorKind::NotADirectory.into());
            }
        }
        let to_is_dir = match self.locate_unlocked(cow, to) {
            Ok((_, to_meta, _)) => {
                if noreplace {
                    return Err(ErrorKind::AlreadyExists.into());
                }
                if from_meta.is_dir() && !to_meta.is_dir() {
                    return Err(ErrorKind::NotADirectory.into());
                }
                if !from_meta.is_dir() && to_meta.is_dir() {
                    return Err(ErrorKind::IsADirectory.into());
                }
                if from_meta.is_dir() && !self.list_unlocked(cow, to)?.is_empty() {
                    return Err(ErrorKind::DirectoryNotEmpty.into());
                }
                to_meta.is_dir()
            }
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };

        copy_up_tree_unlocked(self, cow, from)?;
        if to_is_dir {
            copy_up_unlocked(self, cow, to, false)?;
        } else {
            ensure_parent_dir_unlocked(self, cow, to)?;
        }

        let mut need = Vec::new();
        if self.lower_unlocked(cow, from).is_some() {
            need.push(from);
        }
        if to_is_dir && self.lower_unlocked(cow, to).is_some() {
            need.push(to);
        }
        cow.whiteouts.add_many(&need)?;

        do_rename(&self.upper(from), &self.upper(to))?;
        Ok(true)
    }

    fn exchange_cow(
        &self,
        cow: &Cow,
        a: &Path,
        b: &Path,
        do_rename: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<bool> {
        let _ = self.locate_unlocked(cow, a)?;
        let _ = self.locate_unlocked(cow, b)?;
        if a == b {
            return Ok(false);
        }
        if a.starts_with(b) || b.starts_with(a) {
            return Err(ErrorKind::InvalidInput.into());
        }
        copy_up_tree_unlocked(self, cow, a)?;
        copy_up_tree_unlocked(self, cow, b)?;

        let mut need = Vec::new();
        for rel in [a, b] {
            if self
                .lower_unlocked(cow, rel)
                .is_some_and(|(_, m)| m.is_dir())
            {
                need.push(rel);
            }
        }
        cow.whiteouts.add_many(&need)?;

        do_rename(&self.upper(a), &self.upper(b))?;
        Ok(true)
    }

    /// 建硬链接：校验源与目标后复制源并建链，避免失败污染上层。
    pub fn link(
        &self,
        from: &Path,
        to: &Path,
        do_link: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<()> {
        let Some(cow) = &self.cow else {
            return do_link(&self.upper(from), &self.upper(to));
        };
        let _guard = cow.op.write().unwrap_or_else(|e| e.into_inner());
        let (_, from_meta, _) = self.locate_unlocked(cow, from)?;
        if from_meta.is_dir() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        if self.locate_unlocked(cow, to).is_ok() {
            return Err(ErrorKind::AlreadyExists.into());
        }
        ensure_parent_dir_unlocked(self, cow, to)?;
        let from_up = copy_up_unlocked(self, cow, from, false)?;
        do_link(&from_up, &self.upper(to))
    }

    fn in_upper(&self, rel: &Path) -> bool {
        std::fs::symlink_metadata(self.upper(rel)).is_ok()
    }

    /// 目录里有什么：上层的，加上下层里上层没有、也没被白名单盖住的。
    pub fn list(&self, rel: &Path) -> Result<Vec<DirEntry>> {
        let Some(cow) = &self.cow else {
            return std::fs::read_dir(self.upper(rel))?.collect();
        };
        let _guard = cow.op.read().unwrap_or_else(|e| e.into_inner());
        self.list_unlocked(cow, rel)
    }

    pub(super) fn list_unlocked(&self, cow: &Cow, rel: &Path) -> Result<Vec<DirEntry>> {
        let mut out: Vec<DirEntry> = match std::fs::read_dir(self.upper(rel)) {
            Ok(entries) => entries.collect::<Result<_>>()?,
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        let upper_count = out.len();
        if let Some((low, meta)) = self.lower_unlocked(cow, rel)
            && meta.is_dir()
        {
            let upper_names: Option<HashSet<OsString>> =
                (upper_count > 16).then(|| out.iter().map(|e| e.file_name()).collect());
            for entry in std::fs::read_dir(low)? {
                let entry = entry?;
                let name = entry.file_name();
                let shadowed = match &upper_names {
                    Some(set) => set.contains(&name),
                    None => out[..upper_count].iter().any(|e| e.file_name() == name),
                };
                if !shadowed && !cow.whiteouts.covers(&rel.join(&name)) {
                    out.push(entry);
                }
            }
        } else if upper_count == 0 && !self.in_upper(rel) {
            return Err(ErrorKind::NotFound.into());
        }
        Ok(out)
    }
}
