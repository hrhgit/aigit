//! Unified session lifecycle shared by single CLI commands and
//! `aigit request --stream`.
//!
//! Normal commands call `open(PrepareMode::Normal)` once (open center, register any missing
//! `on-event` cursors such as `hooks/on-event`, align the mirrored `main`
//! branch, close gone worktree changes) and `finish()` once at exit.
//! `aigit request` (single and `--stream`) is a raw passthrough to the kernel:
//! it calls `open(PrepareMode::Request)` (only opening/reopening the center when
//! database identity, visible history or configuration changes) and then runs
//! the same `finish()` for each answer.
use crate::center::{self, Center};
use crate::{mirror, plugin, queue, workdir};
use aigit_core::error::Result;
use aigit_core::platform::{self, FileIdentity, FileStamp};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PrepareMode {
    Normal,
    Readonly,
    ForAbandon,
    Request,
}

/// Explicit lifecycle of the work done by a command before its session closes.
/// One mode avoids invalid combinations of independent flags.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FinishMode {
    Normal { writing: bool },
    QueueRun,
    PluginRun,
    Hook,
}

impl FinishMode {
    pub const fn normal() -> Self {
        Self::Normal { writing: false }
    }

    fn allows_runner(self) -> bool {
        !matches!(self, Self::QueueRun | Self::Hook)
    }

    fn allows_events(self) -> bool {
        !matches!(self, Self::PluginRun | Self::Hook)
    }

    fn writing(self) -> bool {
        matches!(self, Self::Normal { writing: true })
    }
}

/// Long- or short-lived center session shared across single commands and stream lines.
pub struct CenterSession {
    dir: PathBuf,
    background: bool,
    ordinary: bool,
    center: Option<Center>,
    db_id: Option<FileIdentity>,
    cli_db_id: Option<FileIdentity>,
    config_stamp: Vec<Option<FileStamp>>,
    on_event_names: Vec<String>,
    align_result: mirror::AlignResult,
    extra_paths: Vec<PathBuf>,
}

impl CenterSession {
    pub fn new(dir: PathBuf, background: bool) -> Self {
        Self {
            dir,
            background,
            ordinary: false,
            center: None,
            db_id: None,
            cli_db_id: None,
            config_stamp: Vec::new(),
            on_event_names: Vec::new(),
            align_result: mirror::AlignResult::default(),
            extra_paths: global_config_paths()
                .into_iter()
                .chain(
                    ["GIT_SHALLOW_FILE", "GIT_GRAFT_FILE"]
                        .into_iter()
                        .filter_map(std::env::var_os)
                        .map(PathBuf::from),
                )
                .collect(),
        }
    }

    /// Record a center created by `aigit init` so `finish()` handles it uniformly.
    pub fn set_initialized(&mut self, center: Center) -> &Center {
        self.on_event_names = load_on_event_names(&center);
        self.remember(center);
        self.center.as_ref().expect("initialized center")
    }

    fn remember(&mut self, center: Center) {
        self.db_id = center::kernel_db_identity(&center);
        self.cli_db_id = platform::file_identity(center.cli.path());
        self.config_stamp = read_config_stamp(&center, &self.extra_paths);
        self.center = Some(center);
    }

    /// Open the center and take the latest alignment result (used by `queue run`).
    pub fn open_with_align(&mut self) -> Result<(&Center, mirror::AlignResult)> {
        let _ = self.open(PrepareMode::Normal)?;
        let aligned = std::mem::take(&mut self.align_result);
        Ok((self.center.as_ref().expect("opened center"), aligned))
    }

    /// Open the center for one of the explicit command lifecycle modes.
    pub fn open(&mut self, mode: PrepareMode) -> Result<&Center> {
        match mode {
            PrepareMode::Request => self.open_center(),
            PrepareMode::Normal | PrepareMode::Readonly | PrepareMode::ForAbandon => {
                self.prepare_inner(mode)
            }
        }
    }

    fn prepare_inner(&mut self, align: PrepareMode) -> Result<&Center> {
        self.ordinary = true;
        self.open_center()?;
        let center = self.center.as_ref().expect("opened center");
        if let Err(e) = plugin::ensure_noticed(center, &self.on_event_names) {
            complain!("aigit: 没能看有哪些程序要告诉事件：{}", e.message);
        }
        let skip_align = align == PrepareMode::ForAbandon && is_dir_on_main(center, &self.dir);
        if !skip_align {
            let mode = if self.background {
                mirror::AlignMode::Background
            } else {
                mirror::AlignMode::Foreground
            };
            let readonly = align == PrepareMode::Readonly;
            match mirror::align_prepare_opts(center, mode, true, readonly) {
                Ok(res) => self.align_result = res,
                Err(e) => {
                    let name = &center.main_branch;
                    complain!("aigit: 没能对齐分支 {name} 和主干：{}", e.message);
                }
            }
        }
        workdir::close_gone(center);
        Ok(self.center.as_ref().expect("opened center"))
    }

    fn open_center(&mut self) -> Result<&Center> {
        if let Some(center) = self.center.as_ref() {
            // An include can change the effective branch and subscribers without
            // touching the top-level files. done() released the last Git snapshot.
            let changed = center::kernel_db_identity(center) != self.db_id
                || self.config_stamp != read_config_stamp(center, &self.extra_paths);
            let reusable = if changed {
                Ok(false)
            } else {
                center.main_branch_current()
            };
            if !matches!(reusable, Ok(true)) {
                // Even on open failure finish() must not schedule work on the old branch.
                self.reset();
                reusable?;
            } else {
                let cur_cli_id = platform::file_identity(center.cli.path());
                if cur_cli_id != self.cli_db_id {
                    center.cli.reset();
                    self.cli_db_id = cur_cli_id;
                }
            }
        }
        if self.center.is_none() {
            let center = Center::discover(&self.dir)?;
            self.remember(center);
        }
        let center = self.center.as_ref().expect("opened center");
        self.on_event_names = read_on_event_names(center);
        Ok(center)
    }

    /// Clear per-turn CLI and kernel caches after `finish()` on long-lived
    /// handles (`aigit request --stream`).
    pub fn done(&self) {
        if let Some(center) = self.center.as_ref() {
            center.done();
        }
    }

    /// Single unified post-command / post-stream-line finish step:
    /// 1. Let the kernel run `queue::pass` when entries are waiting.
    /// 2. Close detached/gone changes (and, for writing commands, clean changes at main).
    /// 3. Re-read fresh main to decide whether to kick `queue run` and `plugin run`.
    pub fn finish(&mut self, mode: FinishMode) {
        let Some(center) = self.center.as_ref() else {
            return;
        };
        let need_runner = mode.allows_runner();
        let allow_runner = std::env::var_os("AIGIT_NO_RUNNER").is_none();
        let need_events = allow_runner && mode.allows_events() && !self.on_event_names.is_empty();
        // When an unfiltered `on-event` plugin is registered, ask without
        // `on_disk` so `last_event` is exact (0 fsync when idle).
        let exact_events = need_events && plugin::has_unfiltered(center, &self.on_event_names);
        let queue_work = if need_runner && allow_runner {
            center
                .main_info(!exact_events)
                .ok()
                .is_some_and(|info| queue::probe_work(center, &info))
        } else {
            false
        };
        if self.ordinary {
            workdir::close_gone(center);
            if mode.writing() {
                let _ = workdir::close_done_at_main(center, false);
            }
        }
        let main = if (need_runner || need_events) && allow_runner {
            center.main_info(!exact_events).ok()
        } else {
            None
        };
        // Only a newly spawned walk may take over event delivery. It hands
        // off before any external follow command or on exit. A walk already
        // in progress can be blocked inside a callback waiting for this event.
        let defer_events = need_runner
            && allow_runner
            && main
                .as_ref()
                .is_some_and(|info| queue::kick_with(center, info, queue_work));
        if need_events {
            plugin::kick(
                center,
                &self.on_event_names,
                main.as_ref(),
                exact_events,
                defer_events,
            );
        }
        center.clear_warnings();
    }

    fn reset(&mut self) {
        self.center = None;
        self.db_id = None;
        self.cli_db_id = None;
        self.config_stamp.clear();
        self.on_event_names.clear();
        self.align_result = mirror::AlignResult::default();
    }
}

fn is_dir_on_main(center: &Center, dir: &Path) -> bool {
    let Ok((_, gitdir)) = workdir::WorkDir::find(center, dir) else {
        return false;
    };
    let Ok((_, branch)) = center.git.head_position(&gitdir) else {
        return false;
    };
    branch.as_deref() == Some(mirror::branch::branch_ref(center).as_str())
}

fn read_on_event_names(center: &Center) -> Vec<String> {
    match plugin::on_event_names(center) {
        Ok(names) => names,
        Err(e) => {
            complain!("aigit: 没能看有哪些程序要告诉事件：{}", e.message);
            Vec::new()
        }
    }
}

fn load_on_event_names(center: &Center) -> Vec<String> {
    match plugin::notice(center) {
        Ok(names) => names,
        Err(e) => {
            complain!("aigit: 没能看有哪些程序要告诉事件：{}", e.message);
            Vec::new()
        }
    }
}

fn global_config_paths() -> Vec<PathBuf> {
    if let Some(global) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        if global.is_empty() {
            return Vec::new();
        }
        return vec![PathBuf::from(global)];
    }
    let mut paths = Vec::new();
    let home = platform::home_dir();
    if let Some(h) = &home {
        paths.push(h.join(".gitconfig"));
    }
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".config")));
    if let Some(xdg) = xdg {
        paths.push(xdg.join("git").join("config"));
        paths.push(xdg.join("git").join("attributes"));
    }
    paths
}

fn read_config_stamp(center: &Center, extra_paths: &[PathBuf]) -> Vec<Option<FileStamp>> {
    let mut stamps = Vec::with_capacity(7 + extra_paths.len());
    stamps.push(platform::file_stamp(&center.git.common.join("config")));
    // A cached ancestry result for two unchanged commit IDs can change when
    // a shallow clone is deepened or the local parent overrides change.
    stamps.push(platform::file_stamp(&center.git.common.join("shallow")));
    stamps.push(platform::file_stamp(&center.git.common.join("info/grafts")));
    stamps.push(platform::file_stamp(
        &center.git.common.join("info").join("attributes"),
    ));
    stamps.push(platform::file_stamp(&center.dir.join("hooks")));
    stamps.push(platform::file_stamp(
        &center.dir.join("hooks").join(plugin::POINT),
    ));
    stamps.push(platform::file_stamp(
        &center.dir.join("hooks").join(plugin::pre_land::POINT),
    ));
    for path in extra_paths {
        stamps.push(platform::file_stamp(path));
    }
    stamps
}
