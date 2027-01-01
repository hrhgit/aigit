//! `aigit-multi`：多机同步插件（aigit-pro 系列）。
//!
//! 只通过普通的 git 远端搬提交与引用，对本机中心只发内核请求，不依赖内核代码。

pub mod alarms;
mod before_advance;
pub mod branch_check;
pub mod check;
pub mod config;
pub mod control;
pub mod daemon;
mod daemon_support;
pub mod events;
pub mod facts;
pub mod forget;
pub mod identity;
pub mod install;
mod install_report;
pub mod notify;
pub mod own;
pub mod peer_sync;
pub mod recent_yields;
pub mod remote;
mod remote_fault;
pub mod remote_parse;
pub mod round;
mod round_fetch;
mod round_outcome;
pub mod round_push;
mod round_steps;
mod sources;
pub mod state;
pub mod status;
mod status_render;
pub mod sweep;
mod tracking;
pub mod trunk;
pub mod trunk_segment;
pub mod uninstall;
mod versions;
pub mod yield_msg;

pub use aigit_multi_kit::{
    CenterConn, MANIFEST_FORMAT, MainInfo, change_owner, is_own_change, landed, manifest, refs,
};
use aigit_plugin_kit::aigit::PluginLocator;
pub use aigit_plugin_kit::aigit::Point;
use aigit_plugin_kit::fsutil::{self, FileLock};
use aigit_plugin_kit::git::{Git, normalize_repo_path};
use aigit_plugin_kit::platform;
pub use aigit_plugin_kit::{Error, Result, err, format_age, format_duration, now, short_id};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// 本插件在 aigit 里的名字。
pub const NAME: &str = "multi";

/// 当前程序版本串（与 `aigit-multi --version` 输出一致）。
pub fn current_version() -> String {
    aigit_plugin_kit::version::Info::current(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"))
        .text()
}

pub const ROUND_LOCK_WAIT_SECS: u64 = 30;

/// `install` / `uninstall` 登记的钩子点清单。
pub const REGISTER_POINTS: &[Point] = &[Point::OnEvent, Point::Status];

/// 订阅的本机内核事件种类（见 `docs/plugins/kernel-interface/events.md`）。
pub const SUBSCRIBED_EVENTS: &[&str] = &[
    "opened",
    "version",
    "closed",
    "landed",
    "reverted",
    "main_advanced",
];

/// 拿 `round.lock`（最多等 30 秒，拿不到显式报 `busy`）。
pub fn acquire_round_lock(repo: &Repo) -> Result<FileLock> {
    let wait = Duration::from_secs(ROUND_LOCK_WAIT_SECS);
    match fsutil::try_lock_exclusive_checked_within(&repo.round_lock_path(), wait)? {
        Some(lock) => Ok(lock),
        None => err(
            "busy",
            format!("等待正在进行的多机操作释放锁超过 {ROUND_LOCK_WAIT_SECS} 秒，请稍后重试"),
        ),
    }
}

/// 仓库以及插件自己的目录 `<git 公共目录>/aigit/multi`。
#[derive(Debug, Clone)]
pub struct Repo {
    git: Git,
    /// 只给常驻程序这一轮使用，每个来源各自决定是否需要问远端。
    pub(crate) deliveries: std::collections::BTreeMap<String, notify::Delivery>,
    pub state_dir: PathBuf,
}

/// 每轮第一次用到插件时读取一次登记表。下一轮重新读取，空转不增加查询。
#[derive(Default)]
pub(crate) struct Programs(OnceLock<(PluginLocator, std::ffi::OsString)>);

impl Programs {
    pub fn find(&self, repo: &Repo, name: &str) -> Result<PathBuf> {
        let (locator, search) = self.0.get_or_init(|| {
            let locator = PluginLocator::load(repo);
            let path = std::env::var_os("PATH").unwrap_or_default();
            // 登录服务的 PATH 可能没有用户的 bin 目录，从登记的同步程序旁也找一遍。
            let sibling = locator
                .find(NAME)
                .and_then(|p| p.parent().map(Path::to_path_buf));
            let search =
                std::env::join_paths(std::env::split_paths(&path).chain(sibling)).unwrap_or(path);
            (locator, search)
        });
        locator.find_with_path(name, Some(search)).ok_or_else(|| {
            Error::new(
                "plugin_not_found",
                format!("找不到已选用的提供方 aigit-{name}，请安装该程序或调整 aigit-multi 的登记"),
            )
        })
    }
}

impl Deref for Repo {
    type Target = Git;

    fn deref(&self) -> &Git {
        &self.git
    }
}

impl Repo {
    /// 从 `start` 往上找仓库（免子进程快路径优先）。
    pub fn discover(start: &Path) -> Result<Self> {
        let git = Git::discover(start, false)?;
        let state_dir = git.data_dir.join(NAME);
        Ok(Self {
            git,
            state_dir,
            deliveries: Default::default(),
        })
    }

    pub fn daemon_lock_path(&self) -> PathBuf {
        self.state_dir.join("daemon.lock")
    }

    pub fn round_lock_path(&self) -> PathBuf {
        self.state_dir.join("round.lock")
    }

    pub fn state_path(&self) -> PathBuf {
        self.state_dir.join("state.json")
    }

    pub fn daemon_log_path(&self) -> PathBuf {
        self.state_dir.join("daemon.log")
    }

    /// 常驻同步程序当前是否在跑（只读探测 `daemon.lock`，全包唯一入口）。
    pub fn is_daemon_running(&self) -> Result<bool> {
        Ok(fsutil::probe_lock_busy(&self.daemon_lock_path())?)
    }

    /// 当前是否正有一轮同步或互斥多机操作在进行（只读探测 `round.lock`）。
    pub fn is_round_running(&self) -> Result<bool> {
        Ok(fsutil::probe_lock_busy(&self.round_lock_path())?)
    }

    /// 仓库位置标识 `<主机名>:<仓库路径>`（同仓库所有工作目录算出来一致）。
    pub fn site(&self) -> String {
        let host = platform::hostname().unwrap_or_else(|| "unknown".to_string());
        let repo_root = if self.common_dir.file_name().is_some_and(|n| n == ".git") {
            self.common_dir
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.common_dir.clone())
        } else {
            self.common_dir.clone()
        };
        let norm = normalize_repo_path(repo_root);
        format!("{host}:{}", norm.to_string_lossy())
    }

    /// 按内核约定解析本机提交身份 `(name, email)`（`aigit.name`/`user.name`、`aigit.email`/`user.email`）。
    pub fn local_ident(&self) -> Result<(String, String)> {
        let pairs = self.config_regexp_opt(r"^(aigit|user)\.(name|email)$")?;
        let mut aigit_name: Option<String> = None;
        let mut user_name: Option<String> = None;
        let mut aigit_email: Option<String> = None;
        let mut user_email: Option<String> = None;
        for (k, v) in pairs {
            let val = v
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains(['\n', '\r', '\0']))
                .map(str::to_string);
            match k.as_str() {
                "aigit.name" => aigit_name = val,
                "user.name" => user_name = val,
                "aigit.email" => aigit_email = val,
                "user.email" => user_email = val,
                _ => {}
            }
        }
        let name = aigit_name
            .or(user_name)
            .or_else(|| {
                std::env::var("USER")
                    .or_else(|_| std::env::var("USERNAME"))
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty() && !s.contains(['\n', '\r', '\0']))
            })
            .unwrap_or_else(|| "aigit".to_string());
        let email = aigit_email
            .or(user_email)
            .unwrap_or_else(|| format!("{name}@aigit.local"));
        Ok((name, email))
    }
}
