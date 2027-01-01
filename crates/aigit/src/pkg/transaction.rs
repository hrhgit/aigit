//! 安装锁内只有一笔切换。先记原状，再改目标。把整个目录改名是提交点。
use super::manifest::PluginManifest;
use super::store::{
    CURRENT_FILE, PkgStore, UnitState, read_json, real_dir_exists, save_json_atomic,
};
use aigit_core::error::{Result, err};
use aigit_core::platform;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Deserialize, Serialize)]
enum Previous {
    Missing,
    Link(PathBuf),
    File,
    Directory { existed: bool },
}

#[derive(Deserialize, Serialize)]
struct Step {
    path: PathBuf,
    previous: Previous,
}

pub(super) struct Transaction<'a> {
    store: &'a PkgStore,
    journal: PathBuf,
    count: usize,
}

fn discard(root: &Path) -> Result<()> {
    let retired = root.join(".switch-done");
    fs::rename(root.join(".switch"), &retired)?;
    // 已提交，即使清理被打断，下次拿锁时只需继续清理。
    let _ = fs::remove_dir_all(retired);
    Ok(())
}

pub(super) fn recover(root: &Path) -> Result<()> {
    let retired = root.join(".switch-done");
    if real_dir_exists(&retired)? {
        fs::remove_dir_all(retired)?;
    }
    let journal = root.join(".switch");
    if !real_dir_exists(&journal)? {
        return Ok(());
    }
    let mut count = 0;
    while journal.join(format!("{count}.json")).try_exists()? {
        count += 1;
    }
    for index in (0..count).rev() {
        let Step { path, previous } = read_json(&journal.join(format!("{index}.json")))?;
        let saved = journal.join(index.to_string());
        match previous {
            Previous::Missing => platform::remove_entrypoint(&path)?,
            Previous::Link(target) => platform::install_entrypoint(&target, &path)?,
            Previous::File
                if path.parent() == Some(root.join("bin").as_path()) && platform::WINDOWS =>
            {
                platform::install_entrypoint(&saved, &path)?;
            }
            Previous::File => {
                // 备份保留到整笔还原完成，任一步再中断都可重放。
                let temp = tempfile::NamedTempFile::new_in(&journal)?;
                fs::copy(saved, temp.path())?;
                temp.persist(&path).map_err(|e| e.error)?;
            }
            Previous::Directory { existed } => {
                // 旧目录还没搬走或已经搬回时，目标就是原件。
                if existed && !saved.try_exists()? {
                    continue;
                }
                if real_dir_exists(&path)? {
                    fs::remove_dir_all(&path)?;
                }
                if existed {
                    fs::rename(saved, path)?;
                }
            }
        }
    }
    discard(root)
}

impl<'a> Transaction<'a> {
    pub fn new(store: &'a PkgStore) -> Result<Self> {
        let journal = store.root().join(".switch");
        fs::create_dir(&journal)?;
        Ok(Self {
            store,
            journal,
            count: 0,
        })
    }

    pub fn run(mut self, apply: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let root = self.store.root();
        if let Err(cause) = apply(&mut self).and_then(|_| discard(root)) {
            if let Err(e) = recover(root) {
                return err(
                    "switch",
                    format!("{cause}，恢复失败：{e}，备份在 {}", self.journal.display()),
                );
            }
            return Err(cause);
        }
        Ok(())
    }

    fn record(&mut self, path: &Path, previous: Previous) -> Result<()> {
        let step = Step {
            path: path.to_owned(),
            previous,
        };
        save_json_atomic(&self.journal.join(format!("{}.json", self.count)), &step)?;
        self.count += 1;
        Ok(())
    }

    pub fn replace_directory(&mut self, content: &Path, dest: &Path) -> Result<()> {
        if real_dir_exists(dest)? {
            self.take_directory(dest)?;
        } else {
            self.record(dest, Previous::Directory { existed: false })?;
        }
        fs::rename(content, dest)?;
        Ok(())
    }

    pub fn take_directory(&mut self, path: &Path) -> Result<()> {
        let saved = self.journal.join(self.count.to_string());
        self.record(path, Previous::Directory { existed: true })?;
        fs::rename(path, saved)?;
        Ok(())
    }

    fn remember(&mut self, path: &Path) -> Result<()> {
        let previous = if path.is_symlink() {
            Previous::Link(fs::read_link(path)?)
        } else if path.try_exists()? {
            let saved = self.journal.join(self.count.to_string());
            fs::copy(path, &saved)?;
            fs::File::open(saved)?.sync_all()?;
            Previous::File
        } else {
            Previous::Missing
        };
        self.record(path, previous)
    }

    pub fn write_json(&mut self, path: &Path, value: &impl Serialize) -> Result<()> {
        self.remember(path)?;
        save_json_atomic(path, value)?;
        interrupt_after(path);
        Ok(())
    }

    pub fn remove_file(&mut self, path: &Path) -> Result<()> {
        self.remember(path)?;
        platform::remove_entrypoint(path)?;
        interrupt_after(path);
        Ok(())
    }

    pub fn publish(&mut self, target: &Path, link: &Path) -> Result<()> {
        self.remember(link)?;
        platform::install_entrypoint(target, link)?;
        interrupt_after(link);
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
                self.publish(&version_dir.join(&entry.path), &link)?;
            }
        }
        for old in old_bins {
            if !entries.iter().any(|entry| entry.name == *old) {
                self.remove_file(&self.store.stable_bin(old))?;
            }
        }
        self.write_json(&dir.join(CURRENT_FILE), next)
    }
}

// 与 FAIL_SWITCH 不同，直接退出进程，完全绕过错误处理和析构。
#[cfg(debug_assertions)]
fn interrupt_after(path: &Path) {
    if std::env::var_os("AIGIT_PKG_EXIT_AFTER")
        .is_some_and(|name| Some(name.as_os_str()) == path.file_name())
    {
        std::process::exit(86);
    }
}

#[cfg(not(debug_assertions))]
fn interrupt_after(_: &Path) {}
