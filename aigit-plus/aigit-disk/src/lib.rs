//! `aigit-disk`：把工作目录里能还的空间还回去（看占用、清旧缓存、回收做完的工作目录）。
//!
//! 和 aigit 只经命令、事件和 `--json` 来往，不依赖内核的代码。

mod budget;
mod build;
pub mod config;
pub mod du;
pub mod events;
mod fileclass;
pub mod find;
pub mod generated;
pub mod inuse;
pub mod measure;
pub mod owned;
mod pending;
mod project;
pub mod prune;
mod prune_exec;
pub(crate) mod prune_guard;
pub mod prune_ignored;
mod prune_recover;
pub mod prune_report;
pub mod prune_stage;
pub mod remove;
pub mod report;
pub mod space;
pub mod state;
pub mod status;
pub mod sweep;
pub(crate) mod testhook;
pub mod trunk;

pub use aigit_plugin_kit::aigit::Point;
use aigit_plugin_kit::git::Git;
pub use aigit_plugin_kit::{Error, Result, err, format_age, now};
#[cfg(target_os = "macos")]
pub use project::incremental::compare_usage;
use std::ops::Deref;
use std::path::{Path, PathBuf};

/// 本插件在 aigit 里的名字。
pub const NAME: &str = "disk";

/// `install` / `uninstall` 登记的钩子点清单（安装、卸载与 `--help` 共用）。
pub const REGISTER_POINTS: &[Point] = &[Point::OnEvent, Point::Status];

/// 订阅的事件种类。
pub const SUBSCRIBED_EVENTS: &[&str] = &["version", "landed", "closed", "dir_connected"];

/// 仓库，以及插件自己的状态目录 `<git 公共目录>/aigit/disk`。
#[derive(Debug, Clone)]
pub struct Repo {
    git: Git,
    pub state_dir: PathBuf,
}

impl Deref for Repo {
    type Target = Git;

    fn deref(&self) -> &Git {
        &self.git
    }
}

impl Repo {
    /// 从 `start` 往上找仓库。
    pub fn discover(start: &Path) -> Result<Self> {
        let git = Git::discover(start, false)?;
        let state_dir = git.data_dir.join(NAME);
        Ok(Self { git, state_dir })
    }

    pub fn lock_path(&self) -> PathBuf {
        self.state_dir.join("lock")
    }

    pub fn trash_dir(&self) -> PathBuf {
        self.state_dir.join("trash")
    }

    pub fn prune_stage_dir(&self) -> PathBuf {
        self.state_dir.join("prune-stage")
    }

    pub fn preserved_dir(&self) -> PathBuf {
        self.state_dir.join("preserved")
    }

    pub fn state_path(&self) -> PathBuf {
        self.state_dir.join("state.json")
    }

    pub fn sweep_log_path(&self) -> PathBuf {
        self.state_dir.join("sweep.log")
    }
}

/// 给人看的字节数（1024 进制）。
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.1} TB", b / TIB)
    } else if b >= GIB {
        format!("{:.1} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}
