//! Unified center handle and session lifecycle shared by single CLI commands
//! and `aigit request --stream` (W16).
//!
//! Single commands call `prepare()` once (no prior stamps, so every check runs)
//! and `finish()` once at exit. `request --stream` calls the same `prepare()`
//! and `finish()` on every line, caching only what has not changed since the
//! previous line according to filesystem stamps:
//! - center identity (`state.db` / `cli/state.db` file identity) -> reopen on change;
//! - git config & hooks stamps -> reopen center and reload `on-event` plugins;
//! - `refs/aigit/main` + mirrored branch refs and worktree list -> re-run
//!   `mirror::align` / `workdir::close_gone` only when changed.
mod cli_db;
mod handle;

pub use cli_db::CliDb;
pub use handle::{Center, MainInfo};

use crate::{mirror, plugin, workdir};
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use aigit_core::platform::{self, FileIdentity, FileStamp};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

/// Options controlling which parts of `CenterSession::finish` run.
#[derive(Clone, Copy, Default)]
pub struct FinishOpts {
    /// Current command is itself `aigit queue run` (do not re-kick runner).
    pub queue_run: bool,
    /// Current command is itself `aigit plugin run` (do not re-kick event delivery).
    pub handing_events: bool,
    /// Current command is an internal git hook (`main-hook`).
    pub is_hook: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RefSnap {
    Loose(String),
    NotLoose {
        loose: Option<FileStamp>,
        packed: Option<FileStamp>,
        reftable: Option<FileStamp>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MainStamp {
    main: RefSnap,
    branch: RefSnap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorktreeStamp {
    main_checkout: Option<FileIdentity>,
    linked: Vec<(String, String, Option<FileIdentity>, Option<FileIdentity>)>,
}

/// Long- or short-lived center handle shared across single commands and stream lines.
pub struct CenterSession {
    dir: PathBuf,
    background: bool,
    center: Option<Center>,
    db_id: Option<FileIdentity>,
    cli_db_id: Option<FileIdentity>,
    config_stamp: Option<Vec<Option<FileStamp>>>,
    main_stamp: Option<MainStamp>,
    worktree_stamp: Option<WorktreeStamp>,
    on_event_names: Vec<String>,
    align_result: mirror::AlignResult,
    global_config_paths: Vec<PathBuf>,
}

impl CenterSession {
    pub fn new(dir: PathBuf, background: bool) -> Self {
        Self {
            dir,
            background,
            center: None,
            db_id: None,
            cli_db_id: None,
            config_stamp: None,
            main_stamp: None,
            worktree_stamp: None,
            on_event_names: Vec::new(),
            align_result: mirror::AlignResult::default(),
            global_config_paths: global_config_paths(),
        }
    }

    /// Record a center created by `aigit init` so `finish()` handles it uniformly.
    pub fn set_initialized(&mut self, center: Center) -> &Center {
        self.db_id = platform::file_identity(&center.dir.join("state.db"));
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

    /// Ensure the center is open and up to date with on-disk state.
    ///
    /// On the first call (single command or first stream line), all checks run.
    /// On subsequent calls in a stream, only parts whose stamps changed are redone.
    pub fn prepare(&mut self) -> Result<&Center> {
        self.prepare_inner(true)
    }

    /// Prepare the center for a raw `aigit request` call.
    ///
    /// Only `op: "changes"` runs `workdir::close_gone` (which queries `op: "changes"`
    /// and therefore reconciles `refs/aigit/main`). Other requests — especially
    /// non-reconciling `op: "queue"` and atomic `QueueV3` transitions — must not
    /// have `reconcile()` triggered before they run.
    pub fn prepare_for_request(&mut self, req: &serde_json::Value) -> Result<&Center> {
        let run_close_gone = req.get("op").and_then(serde_json::Value::as_str) == Some("changes");
        self.prepare_inner(run_close_gone)
    }

    fn prepare_inner(&mut self, run_close_gone: bool) -> Result<&Center> {
        if let Some(center) = self.center.as_ref() {
            if platform::file_identity(&center.dir.join("state.db")) != self.db_id {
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
            self.db_id = platform::file_identity(&center.dir.join("state.db"));
            self.cli_db_id = platform::file_identity(center.cli.path());
            self.center = Some(center);
        }

        let cur_cfg = read_config_stamp(
            self.center.as_ref().expect("opened center"),
            &self.global_config_paths,
        );
        let config_changed = self.config_stamp.as_ref() != Some(&cur_cfg);
        if config_changed {
            if self.config_stamp.is_some() {
                let reopened = Center::discover(&self.dir)?;
                self.db_id = platform::file_identity(&reopened.dir.join("state.db"));
                self.cli_db_id = platform::file_identity(reopened.cli.path());
                self.center = Some(reopened);
            }
            let center = self.center.as_ref().expect("opened center");
            self.on_event_names = load_on_event_names(center);
            self.config_stamp = Some(cur_cfg);
            self.worktree_stamp = None;
        }

        let center = self.center.as_ref().expect("opened center");
        let first = self.main_stamp.is_none();
        let cur_main = if first {
            None
        } else {
            Some(read_main_stamp(center))
        };
        let main_changed = first || config_changed || self.main_stamp != cur_main;
        let (cur_wt, wt_changed) = if run_close_gone {
            let cur_wt = read_worktree_stamp(center);
            let changed = self.worktree_stamp.as_ref() != Some(&cur_wt);
            (Some(cur_wt), changed)
        } else {
            (None, false)
        };

        if main_changed || wt_changed {
            let mode = if self.background {
                mirror::AlignMode::Background
            } else {
                mirror::AlignMode::Foreground
            };
            match mirror::align_prepare(center, mode, wt_changed) {
                Ok(res) => self.align_result = res,
                Err(e) => {
                    let name = &center.main_branch;
                    eprintln!("aigit: 没能对齐分支 {name} 和主干：{}", e.message);
                }
            }
            self.main_stamp = Some(read_main_stamp(center));
        }
        if let Some(cur_wt) = cur_wt
            && wt_changed
        {
            if let Err(e) = workdir::close_gone(center) {
                eprintln!("aigit: 没能结束工作目录已经不在的改动：{}", e.message);
            }
            self.worktree_stamp = Some(cur_wt);
        }

        Ok(self.center.as_ref().expect("opened center"))
    }

    /// Single unified post-command / post-stream-line finish step:
    /// 1. Kick the queue/spread runner if queue work is due or `spread_seen != main`.
    /// 2. Kick event delivery if on-event plugins have undelivered events.
    pub fn finish(&mut self, opts: FinishOpts) {
        let Some(center) = self.center.as_ref() else {
            return;
        };
        let need_runner = !opts.queue_run && !opts.is_hook;
        let need_events = !opts.handing_events && !opts.is_hook && !self.on_event_names.is_empty();
        // Coalesce `op: "main"` once across runner kick and plugin kick. When an
        // unfiltered `on-event` plugin is registered, ask without `on_disk` so
        // `last_event` is exact (0 fsync when idle; skips `op: "events"` probe).
        let exact_events = need_events && plugin::has_unfiltered(center, &self.on_event_names);
        let main = if (need_runner || need_events) && std::env::var_os("AIGIT_NO_RUNNER").is_none()
        {
            center.main_info(!exact_events).ok()
        } else {
            None
        };
        // Before plugins are kicked: an overdue alarm raised here is theirs too.
        if need_runner {
            workdir::kick_runner(center, main.as_ref());
        }
        if need_events {
            plugin::kick(center, &self.on_event_names, main.as_ref(), exact_events);
        }
        center.clear_warnings();
    }

    fn reset(&mut self) {
        self.center = None;
        self.db_id = None;
        self.cli_db_id = None;
        self.config_stamp = None;
        self.main_stamp = None;
        self.worktree_stamp = None;
        self.on_event_names.clear();
        self.align_result = mirror::AlignResult::default();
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
    let mut stamps = Vec::with_capacity(4 + global_paths.len());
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

fn read_ref_snap(common: &Path, ref_name: &str) -> RefSnap {
    let path = common.join(ref_name);
    if let Ok(text) = fs::read_to_string(&path) {
        let trimmed = text.trim();
        if aigit_core::git::is_id(trimmed) {
            return RefSnap::Loose(trimmed.to_string());
        }
    }
    RefSnap::NotLoose {
        loose: platform::file_stamp(&path),
        packed: platform::file_stamp(&common.join("packed-refs")),
        reftable: platform::file_stamp(&common.join("reftable").join("tables.list")),
    }
}

fn read_main_stamp(center: &Center) -> MainStamp {
    let branch_ref = format!("refs/heads/{}", center.main_branch);
    MainStamp {
        main: read_ref_snap(&center.git.common, MAIN),
        branch: read_ref_snap(&center.git.common, &branch_ref),
    }
}

fn read_worktree_stamp(center: &Center) -> WorktreeStamp {
    let common = &center.git.common;
    let main_checkout = (common.file_name() == Some(OsStr::new(".git")))
        .then(|| {
            common
                .parent()
                .and_then(|p| platform::file_identity(&p.join(".git")))
        })
        .flatten();
    let mut linked = Vec::new();
    if let Ok(entries) = fs::read_dir(common.join("worktrees")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let ptr = fs::read_to_string(path.join("gitdir")).unwrap_or_default();
            let raw = Path::new(ptr.trim());
            let git_file = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                path.join(raw)
            };
            let git_file_id = platform::file_identity(&git_file);
            let dir_id = platform::file_identity(&path.join("aigit-dir-id"));
            linked.push((name, ptr, git_file_id, dir_id));
        }
    }
    linked.sort_by(|a, b| a.0.cmp(&b.0));
    WorktreeStamp {
        main_checkout,
        linked,
    }
}
