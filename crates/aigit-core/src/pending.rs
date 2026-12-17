//! Live requests offered to the next holder of the corresponding writer lock.
use crate::error::Result;
use crate::platform;
use serde::{Serialize, de::DeserializeOwned};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub(crate) struct Ticket {
    path: PathBuf,
    _owner: File,
}

impl Ticket {
    pub(crate) fn offer(dir: &Path, request: &impl Serialize) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let tmp = dir.join(crate::names::new_id()?);
        let mut file = File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&tmp)?;
        file.write_all(&serde_json::to_vec(request)?)?;
        file.lock_shared()?;
        let path = tmp.with_extension("ready");
        fs::rename(tmp, &path)?;
        Ok(Self { path, _owner: file })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub(crate) fn collect<T: DeserializeOwned>(dir: &Path) -> Result<Vec<(PathBuf, T)>> {
    let mut peers = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "ready") {
            continue;
        }
        if let Some(peer) = read_live(&path) {
            peers.push((path, peer));
        }
    }

    Ok(peers)
}

// A peer owns its request and may disappear. Only take work we can
// read in full from a live caller, otherwise leave it to its owner.
fn read_live<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let mut file = File::options().read(true).write(true).open(path).ok()?;
    if platform::try_take(&file).ok()? {
        return None;
    }
    let mut data = Vec::new();
    file.read_to_end(&mut data).ok()?;
    serde_json::from_slice(&data).ok()
}
