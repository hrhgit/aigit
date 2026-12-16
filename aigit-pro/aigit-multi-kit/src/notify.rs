//! 只用文件戳决定要不要再问 Git。引用值仍由 Git 解释，兼顾松散引用、打包与 reftable。
use crate::{Repo, Result};
use aigit_plugin_kit::platform::{FileStamp, file_stamp};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

#[derive(Default)]
pub struct RefWatch {
    files: BTreeMap<PathBuf, Option<FileStamp>>,
}

impl RefWatch {
    pub fn new(dir: &Path, roots: &[&str]) -> Self {
        let mut watch = Self::default();
        for file in ["packed-refs", "reftable/tables.list"] {
            watch.add(dir.join(file));
        }
        for root in roots {
            watch.add(dir.join(root));
        }
        watch
    }

    fn add(&mut self, path: PathBuf) {
        self.files.insert(path.clone(), file_stamp(&path));
    }

    /// 名字带目录的主分支在自己的目录里换引用，根目录的戳可能不变。
    pub fn add_parents(&mut self, dir: &Path, refs: impl Iterator<Item = String>) {
        for name in refs {
            let path = dir.join(name);
            for parent in path.ancestors().skip(1) {
                if parent == dir || self.files.contains_key(parent) {
                    break;
                }
                self.add(parent.to_owned());
            }
        }
    }

    pub fn changed(&mut self) -> bool {
        let mut changed = false;
        for (path, previous) in &mut self.files {
            let current = file_stamp(path);
            changed |= current != *previous;
            *previous = current;
        }
        changed
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Ready,
    Changed,
}

#[derive(Serialize, Deserialize)]
pub struct Signal {
    pub protocol: u8,
    pub event: Event,
}

fn emit(event: Event) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(
        out,
        "{}",
        serde_json::to_string(&Signal { protocol: 1, event })?
    )?;
    out.flush()?;
    Ok(())
}

/// 默认持续等待；由客户端拉起时 stdin 管道随父进程或 SSH 断开而关闭。
pub fn serve(path: &Path, once: bool, connected: bool) -> Result<()> {
    let repo = Repo::discover(path, false)?;
    let refs = ["refs/heads/", "refs/aigit/machines/", "refs/aigit/facts/"];
    let mut watch = RefWatch::new(&repo.common_dir, &refs);
    let mut previous = repo.list_refs_many(&refs)?;
    watch.add_parents(&repo.common_dir, previous.keys().cloned());
    let (sender, disconnected) = mpsc::channel::<()>();
    if connected {
        let sender = sender.clone();
        std::thread::spawn(move || {
            let _ = std::io::stdin().read(&mut [0]);
            let _ = sender.send(());
        });
    }
    emit(Event::Ready)?;
    while disconnected
        .recv_timeout(Duration::from_millis(250))
        .is_err()
    {
        if !watch.changed() {
            continue;
        }
        let current = repo.list_refs_many(&refs)?;
        watch.add_parents(&repo.common_dir, current.keys().cloned());
        if current != previous {
            emit(Event::Changed)?;
            if once {
                break;
            }
            previous = current;
        }
    }
    Ok(())
}
