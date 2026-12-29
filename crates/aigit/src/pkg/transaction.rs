//! 依照实际写入的逆序恢复入口、激活记录和被替换的版本目录。
use super::manifest::PluginManifest;
use super::store::{CURRENT_FILE, PkgStore, UnitState, save_state};
use aigit_core::error::{Result, err};
use aigit_core::platform;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

enum Previous {
    Missing,
    Link(PathBuf),
    File(PathBuf),
    Directory(Option<PathBuf>),
}

pub(super) struct Transaction<'a> {
    store: &'a PkgStore,
    backup: TempDir,
    undo: Vec<(PathBuf, Previous)>,
}

impl<'a> Transaction<'a> {
    pub fn new(store: &'a PkgStore) -> Result<Self> {
        let backup = tempfile::Builder::new()
            .prefix(".switch-")
            .tempdir_in(store.root())?;
        Ok(Self {
            store,
            backup,
            undo: Vec::new(),
        })
    }

    pub fn run(&mut self, apply: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let Err(cause) = apply(self) else {
            return Ok(());
        };
        let mut errors = Vec::new();
        for (path, prev) in self.undo.drain(..).rev() {
            let restored = match prev {
                Previous::Missing => platform::remove_entrypoint(&path),
                Previous::Link(target) => platform::install_entrypoint(&target, &path),
                Previous::File(saved) => fs::rename(saved, &path),
                Previous::Directory(saved) => {
                    let clear = if path.is_dir() {
                        fs::remove_dir_all(&path)
                    } else {
                        Ok(())
                    };
                    clear.and_then(|()| match saved {
                        Some(old) => fs::rename(old, &path),
                        None => Ok(()),
                    })
                }
            };
            if let Err(e) = restored {
                errors.push(format!("{}：{e}", path.display()));
            }
        }
        if errors.is_empty() {
            return Err(cause);
        }
        let saved = self.backup.path().to_path_buf();
        self.backup.disable_cleanup(true);
        err(
            "switch",
            format!(
                "{cause}，恢复失败：{}，备份在 {}",
                errors.join("、"),
                saved.display()
            ),
        )
    }

    pub fn replace_directory(&mut self, content: &Path, dest: &Path) -> Result<()> {
        let saved = if dest.try_exists()? {
            let old = self.backup.path().join(self.undo.len().to_string());
            fs::rename(dest, &old)?;
            Some(old)
        } else {
            None
        };
        self.undo
            .push((dest.to_owned(), Previous::Directory(saved)));
        fs::rename(content, dest)?;
        Ok(())
    }

    pub fn take_directory(&mut self, path: &Path) -> Result<()> {
        let saved = self.backup.path().join(self.undo.len().to_string());
        fs::rename(path, &saved)?;
        self.undo
            .push((path.to_owned(), Previous::Directory(Some(saved))));
        Ok(())
    }

    pub fn finish(self) -> Result<()> {
        let path = self.backup.path().to_owned();
        self.backup.close().map_err(|e| {
            aigit_core::error::Error::new(
                "remove",
                format!("卸载已生效，清理 {} 失败：{e}", path.display()),
            )
        })
    }

    fn remember(&mut self, path: &Path) -> Result<()> {
        let previous = if path.is_symlink() {
            Previous::Link(fs::read_link(path)?)
        } else if path.try_exists()? {
            let saved = self.backup.path().join(self.undo.len().to_string());
            fs::copy(path, &saved)?;
            Previous::File(saved)
        } else {
            Previous::Missing
        };
        self.undo.push((path.to_owned(), previous));
        Ok(())
    }

    pub fn switch(
        &mut self,
        id: &str,
        manifest: Option<&PluginManifest>,
        old_bins: &[String],
        next: &UnitState,
    ) -> Result<()> {
        if std::env::var_os("AIGIT_PKG_FAIL_SWITCH").is_some_and(|v| v == id) {
            return err("switch", format!("测试注入切换失败：{id}"));
        }
        let dir = self.store.unit_dir(id);
        let entries = manifest.map_or(&[][..], |m| m.entrypoints.as_slice());
        if let Some(m) = manifest {
            let version_dir = dir.join(m.version.to_string());
            for entry in entries {
                let link = self.store.stable_bin(&entry.name);
                if !old_bins.contains(&entry.name) && (link.is_symlink() || link.try_exists()?) {
                    return err("entrypoint", format!("{} 已被占用，已保留", link.display()));
                }
                self.remember(&link)?;
                if let Err(e) = platform::install_entrypoint(&version_dir.join(&entry.path), &link)
                {
                    // 原子替换失败时旧入口仍在，尤其是 Windows 下正在运行的程序。
                    self.undo.pop();
                    return Err(e.into());
                }
            }
        }
        for old in old_bins {
            if !entries.iter().any(|entry| entry.name == *old) {
                let bin = self.store.stable_bin(old);
                self.remember(&bin)?;
                platform::remove_entrypoint(&bin)?;
            }
        }
        self.remember(&dir.join(CURRENT_FILE))?;
        save_state(&dir, next)
    }
}
