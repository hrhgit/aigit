//! 入口按磁盘上的实际目标认领。版本目录只在历史已更新、收据仍相符时回收。
use super::archive::digest;
use super::store::{
    PkgStore, RECEIPT_FILE, Receipt, UnitState, check_installed_version, inventory, load_state,
    read_json, real_dir_exists,
};
use aigit_core::error::{Result, err};
use semver::Version;
use std::fs;
use std::path::{Path, PathBuf};

impl UnitState {
    pub fn activate(&mut self, version: &Version) {
        self.history.retain(|v| v != version);
        self.history.push(version.clone());
        self.trim_history();
    }

    pub fn trim_history(&mut self) -> bool {
        let excess = self.history.len().saturating_sub(3);
        self.history.drain(..excess);
        excess != 0
    }
}

pub(super) fn matches_entry(link: &Path, target: &Path) -> Result<bool> {
    if link.is_symlink() {
        return Ok(link
            .canonicalize()
            .is_ok_and(|actual| target.canonicalize().ok() == Some(actual)));
    }
    Ok(std::env::consts::EXE_SUFFIX == ".exe"
        && link.is_file()
        && digest(&mut fs::File::open(link)?)? == digest(&mut fs::File::open(target)?)?)
}

pub(super) struct Repair {
    pub id: String,
    pub target: PathBuf,
    pub link: PathBuf,
}

impl PkgStore {
    /// 切换、卸载、回退共用。先验证归属，避免执行或覆盖别人放的程序。
    pub(super) fn inspect_entries(&self, id: &str) -> Result<Vec<Repair>> {
        let dir = self.unit_dir(id);
        let state = load_state(&dir)?;
        let Some(active) = state.history.last() else {
            return Ok(Vec::new());
        };
        let manifest = check_installed_version(&dir, id, active)?;
        let mut repairs = Vec::new();
        for entry in manifest.entrypoints {
            let link = self.stable_bin(&entry.name);
            let target = dir.join(active.to_string()).join(&entry.path);
            if matches_entry(&link, &target)? {
                continue;
            }
            if (link.is_symlink() || link.try_exists()?)
                && !owned_entry(&dir, id, &entry.path, &link)?
            {
                return err(
                    "entrypoint",
                    format!("{} 被其他文件占用，已保留", link.display()),
                );
            }
            repairs.push(Repair {
                id: id.to_owned(),
                link,
                target,
            });
        }
        Ok(repairs)
    }

    pub fn clear_stages(&self) -> Result<()> {
        let mut units = vec![self.unit_dir("core")];
        let plugins = self.root().join("plugins");
        if real_dir_exists(&plugins)? {
            for entry in fs::read_dir(plugins)? {
                let entry = entry?;
                if entry.file_type()?.is_dir()
                    && entry
                        .file_name()
                        .to_str()
                        .is_some_and(super::manifest::valid_id)
                {
                    units.push(entry.path());
                }
            }
        }
        for dir in units {
            if real_dir_exists(&dir)? {
                for entry in fs::read_dir(dir)? {
                    let entry = entry?;
                    if entry.file_type()?.is_dir()
                        && entry.file_name().to_string_lossy().starts_with(".stage-")
                    {
                        fs::remove_dir_all(entry.path())?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn collect_versions(&self, id: &str) -> Result<()> {
        let dir = self.unit_dir(id);
        let state = load_state(&dir)?;
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let Some(version) = entry
                .file_name()
                .to_str()
                .and_then(|v| Version::parse(v).ok())
            else {
                continue;
            };
            if state.history.contains(&version) || !entry.file_type()?.is_dir() {
                continue;
            }
            let path = entry.path();
            if check_installed_version(&dir, id, &version).is_ok()
                && let Ok(receipt) = read_json::<Receipt>(&path.join(RECEIPT_FILE))
                && inventory(&path).is_ok_and(|files| files == receipt.files)
            {
                // 中断后按暂存目录清，避免留下缺收据的半个版本。
                let stage = tempfile::Builder::new()
                    .prefix(".stage-")
                    .tempdir_in(&dir)?;
                fs::rename(path, stage.path().join("pkg"))?;
                stage.close()?;
            }
        }
        Ok(())
    }
}

fn owned_entry(dir: &Path, id: &str, relative: &Path, link: &Path) -> Result<bool> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if let Some(version) = entry
            .file_name()
            .to_str()
            .and_then(|v| Version::parse(v).ok())
            && let Ok(manifest) = check_installed_version(dir, id, &version)
            && manifest.entrypoints.iter().any(|bin| bin.path == relative)
            && matches_entry(link, &entry.path().join(relative))?
        {
            return Ok(true);
        }
    }
    Ok(false)
}
