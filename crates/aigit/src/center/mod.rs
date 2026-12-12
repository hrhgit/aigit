//! Unified center handle and session lifecycle shared by single CLI commands
//! and `aigit request --stream`.
//!
//! Normal commands call `prepare()` once (open center, register any missing
//! `on-event` cursors such as `hooks/on-event`, align the mirrored `main`
//! branch, close gone worktree changes) and `finish()` once at exit.
//! `aigit request` (single and `--stream`) is a raw passthrough to the kernel:
//! it calls `open_for_request()` (only opening/reopening the center when
//! `state.db`, `cli/state.db`, or git config/hooks stamps change) and then runs
//! the same `finish()` after writing and flushing each answer.
mod cli_db;
mod handle;

pub use cli_db::CliDb;
pub use handle::{Center, MainInfo};

use crate::{mirror, plugin, workdir};
use aigit_core::error::Result;
use aigit_core::platform::{self, FileIdentity, FileStamp};
use std::path::{Path, PathBuf};

const KERNEL_DB: &str = "state.db";

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrepareAlign {
    Normal,
    Readonly,
    ForAbandon,
}

/// Whether `common` already contains an initialized aigit center.
pub fn is_initialized(common: &Path) -> bool {
    common.join("aigit").join(KERNEL_DB).is_file()
}

/// Options controlling which parts of `CenterSession::finish` run.
#[derive(Clone, Copy, Default)]
pub struct FinishOpts {
    /// Current command is itself `aigit queue run` (do not re-kick runner).
    pub queue_run: bool,
    /// Current command is itself `aigit plugin run` (do not re-kick event delivery).
    pub handing_events: bool,
    /// Current command is an internal git hook (`main-hook`).
    pub is_hook: bool,
    /// Current command writes repository/workdir state (eligible to close clean
    /// changes already on main).
    pub writing: bool,
}

/// Long- or short-lived center handle shared across single commands and stream lines.
pub struct CenterSession {
    dir: PathBuf,
    background: bool,
    ordinary: bool,
    center: Option<Center>,
    db_id: Option<FileIdentity>,
    cli_db_id: Option<FileIdentity>,
    config_stamp: Option<Vec<Option<FileStamp>>>,
    on_event_names: Vec<String>,
    align_result: mirror::AlignResult,
    global_config_paths: Vec<PathBuf>,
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
            config_stamp: None,
            on_event_names: Vec::new(),
            align_result: mirror::AlignResult::default(),
            global_config_paths: global_config_paths(),
        }
    }

    /// Record a center created by `aigit init` so `finish()` handles it uniformly.
    pub fn set_initialized(&mut self, center: Center) -> &Center {
        self.db_id = platform::file_identity(&center.dir.join(KERNEL_DB));
        self.cli_db_id = platform::file_identity(center.cli.path());
        self.on_event_names = load_on_event_names(&center);
        self.center = Some(center);
        self.center.as_ref().expect("initialized center")
    }

    /// Prepare the center and take the latest `AlignResult` (used by `queue run`).
    pub fn prepare_with_align(&mut self) -> Result<(&Center, mirror::AlignResult)> {
        let _ = self.prepare()?;
        let aligned = std::mem::take(&mut self.align_result);
        Ok((self.center.as_ref().expect("opened center"), aligned))
    }

    /// Open (or reopen on DB/config change) the center for a raw `aigit request`
    /// call without registering event cursors, aligning `main`, or closing gone
    /// worktree changes.
    pub fn open_for_request(&mut self) -> Result<&Center> {
        self.open_center()
    }

    /// Prepare the center for a normal CLI command: open center, notice any
    /// unregistered `on-event` hooks/plugins, align `aigit.main`, and close
    /// gone worktree changes.
    pub fn prepare(&mut self) -> Result<&Center> {
        self.prepare_inner(PrepareAlign::Normal)
    }

    /// Read-only prepare for `aigit status`: skips pending write-journal
    /// recovery, settling `merging`/`following`, and renaming corrupt state
    /// files on the main checkout (X22).
    pub fn prepare_readonly(&mut self) -> Result<&Center> {
        self.prepare_inner(PrepareAlign::Readonly)
    }

    /// Prepare for `aigit abandon`: skips `mirror::align` when `self.dir` is
    /// checked out on `aigit.main` so un-ingested commits there are never
    /// silently ingested into `refs/aigit/main` before `abandon` checks them (X38).
    pub fn prepare_for_abandon(&mut self) -> Result<&Center> {
        self.prepare_inner(PrepareAlign::ForAbandon)
    }

    fn prepare_inner(&mut self, align: PrepareAlign) -> Result<&Center> {
        self.ordinary = true;
        self.open_center()?;
        let center = self.center.as_ref().expect("opened center");
        if let Err(e) = plugin::ensure_noticed(center, &self.on_event_names) {
            eprintln!("aigit: 没能看有哪些程序要告诉事件：{}", e.message);
        }
        let skip_align = align == PrepareAlign::ForAbandon && is_dir_on_main(center, &self.dir);
        if !skip_align {
            let mode = if self.background {
                mirror::AlignMode::Background
            } else {
                mirror::AlignMode::Foreground
            };
            let readonly = align == PrepareAlign::Readonly;
            match mirror::align_prepare_opts(center, mode, true, readonly) {
                Ok(res) => self.align_result = res,
                Err(e) => {
                    let name = &center.main_branch;
                    eprintln!("aigit: 没能对齐分支 {name} 和主干：{}", e.message);
                }
            }
        }
        workdir::close_gone(center);
        Ok(self.center.as_ref().expect("opened center"))
    }

    fn open_center(&mut self) -> Result<&Center> {
        if let Some(center) = self.center.as_ref() {
            if platform::file_identity(&center.dir.join(KERNEL_DB)) != self.db_id {
                self.reset();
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
            self.db_id = platform::file_identity(&center.dir.join(KERNEL_DB));
            self.cli_db_id = platform::file_identity(center.cli.path());
            self.center = Some(center);
        }

        let cur_cfg = read_config_stamp(
            self.center.as_ref().expect("opened center"),
            &self.global_config_paths,
        );
        if self.config_stamp.as_ref() != Some(&cur_cfg) {
            if self.config_stamp.is_some() {
                let reopened = Center::discover(&self.dir)?;
                self.db_id = platform::file_identity(&reopened.dir.join(KERNEL_DB));
                self.cli_db_id = platform::file_identity(reopened.cli.path());
                self.center = Some(reopened);
            }
            let center = self.center.as_ref().expect("opened center");
            self.on_event_names = read_on_event_names(center);
            self.config_stamp = Some(cur_cfg);
        }

        Ok(self.center.as_ref().expect("opened center"))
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
    pub fn finish(&mut self, opts: FinishOpts) {
        let Some(center) = self.center.as_ref() else {
            return;
        };
        let need_runner = !opts.queue_run && !opts.is_hook;
        let need_events = !opts.handing_events && !opts.is_hook && !self.on_event_names.is_empty();
        // When an unfiltered `on-event` plugin is registered, ask without
        // `on_disk` so `last_event` is exact (0 fsync when idle).
        let exact_events = need_events && plugin::has_unfiltered(center, &self.on_event_names);
        let allow_runner = std::env::var_os("AIGIT_NO_RUNNER").is_none();
        let queue_work = if need_runner && allow_runner {
            center
                .main_info(!exact_events)
                .ok()
                .is_some_and(|info| workdir::probe_queue_work(center, &info))
        } else {
            false
        };
        if self.ordinary {
            workdir::close_gone(center);
            if opts.writing {
                let _ = workdir::close_done_at_main(center, false);
            }
        }
        let main = if (need_runner || need_events) && allow_runner {
            center.main_info(!exact_events).ok()
        } else {
            None
        };
        // When main just advanced with an empty queue and idle workdirs need
        // `spread`, let the spread runner's own `finish()` spawn `plugin run`
        // right after `spread` completes (while still initializing missing
        // event cursors synchronously here).
        let defer_events = need_runner
            && allow_runner
            && main
                .as_ref()
                .is_some_and(|info| workdir::kick_runner_with(center, info, queue_work));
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
        self.config_stamp = None;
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
            eprintln!("aigit: 没能看有哪些程序要告诉事件：{}", e.message);
            Vec::new()
        }
    }
}

fn load_on_event_names(center: &Center) -> Vec<String> {
    match plugin::notice(center) {
        Ok(names) => names,
        Err(e) => {
            eprintln!("aigit: 没能看有哪些程序要告诉事件：{}", e.message);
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

fn read_config_stamp(center: &Center, global_paths: &[PathBuf]) -> Vec<Option<FileStamp>> {
    let mut stamps = Vec::with_capacity(5 + global_paths.len());
    stamps.push(platform::file_stamp(&center.git.common.join("config")));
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
    for path in global_paths {
        stamps.push(platform::file_stamp(path));
    }
    stamps
}
