//! Unified center session lifecycle shared by single CLI commands and
//! `aigit request --stream` (W16).
//!
//! Single commands call `prepare()` once (no prior stamps, so every check runs)
//! and `finish()` once at exit. `request --stream` calls the same `prepare()`
//! and `finish()` on every line, caching only what has not changed since the
//! previous line according to filesystem stamps:
//! - center identity (`state.db` file identity) -> reopen `Store` on change;
//! - git config & hooks stamps -> reload config-derived state (`main_branch`,
//!   `on-event` plugins, merge policy);
//! - `refs/aigit/main` + mirrored branch refs and worktree list -> re-run
//!   `mirror::align` / `workdir::close_gone` only when changed.
use crate::{mainhook, mirror, plugin, workdir};
use aigit_core::error::Result;
use aigit_core::platform::{self, FileIdentity, FileStamp};
use aigit_core::store::{MAIN, Store};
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
    store: Option<Store>,
    db_id: Option<FileIdentity>,
    config_stamp: Option<Vec<Option<FileStamp>>>,
    main_stamp: Option<MainStamp>,
    worktree_stamp: Option<WorktreeStamp>,
    on_event_names: Vec<String>,
    align_result: mirror::AlignResult,
    global_config_paths: Vec<PathBuf>,
}

impl CenterSession {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            store: None,
            db_id: None,
            config_stamp: None,
            main_stamp: None,
            worktree_stamp: None,
            on_event_names: Vec::new(),
            align_result: mirror::AlignResult::default(),
            global_config_paths: global_config_paths(),
        }
    }

    /// Record a store created by `aigit init` so `finish()` handles it uniformly.
    pub fn set_initialized(&mut self, store: Store) -> &Store {
        self.db_id = platform::file_identity(&store.dir.join("state.db"));
        self.on_event_names = match plugin::notice(&store) {
            Ok(names) => names,
            Err(e) => {
                eprintln!("aigit: 没能看有哪些程序要告诉事件：{}", e.message);
                Vec::new()
            }
        };
        self.store = Some(store);
        self.store.as_ref().expect("initialized center")
    }

    /// Prepare the center and take the latest `AlignResult` (used by `queue run`).
    pub fn prepare_with_align(&mut self) -> Result<(&Store, mirror::AlignResult)> {
        let _ = self.prepare()?;
        let aligned = std::mem::take(&mut self.align_result);
        Ok((self.store.as_ref().expect("opened center"), aligned))
    }

    /// Ensure the center is open and up to date with on-disk state.
    ///
    /// On the first call (single command or first stream line), all checks run.
    /// On subsequent calls in a stream, only parts whose stamps changed are redone.
    pub fn prepare(&mut self) -> Result<&Store> {
        self.prepare_inner(true)
    }

    /// Same as `prepare`, but skips `mirror::align` (used by `op: "advance"`
    /// with `rewind: true` so pre-command intake does not move `refs/aigit/main`
    /// before `base` is checked).
    pub fn prepare_without_align(&mut self) -> Result<&Store> {
        self.prepare_inner(false)
    }

    fn prepare_inner(&mut self, run_align: bool) -> Result<&Store> {
        if let Some(store) = self.store.as_ref()
            && platform::file_identity(&store.dir.join("state.db")) != self.db_id
        {
            self.reset();
        }
        if self.store.is_none() {
            let store = Store::discover(&self.dir)?;
            self.db_id = platform::file_identity(&store.dir.join("state.db"));
            self.store = Some(store);
        }

        let cur_cfg = read_config_stamp(
            self.store.as_ref().expect("opened center"),
            &self.global_config_paths,
        );
        let config_changed = self.config_stamp.as_ref() != Some(&cur_cfg);
        if config_changed {
            if self.config_stamp.is_some() {
                self.store
                    .as_mut()
                    .expect("opened center")
                    .reload_config()?;
            }
            let store = self.store.as_ref().expect("opened center");
            self.on_event_names = match plugin::notice(store) {
                Ok(names) => names,
                Err(e) => {
                    eprintln!("aigit: 没能看有哪些程序要告诉事件：{}", e.message);
                    Vec::new()
                }
            };
            self.config_stamp = Some(cur_cfg);
        }

        let store = self.store.as_ref().expect("opened center");
        let first = self.main_stamp.is_none();
        let cur_main = if first {
            None
        } else {
            Some(read_main_stamp(store))
        };
        let cur_wt = read_worktree_stamp(store);
        let main_changed = first || config_changed || self.main_stamp != cur_main;
        let wt_changed = first || config_changed || self.worktree_stamp.as_ref() != Some(&cur_wt);

        if run_align {
            if main_changed || wt_changed {
                match mirror::align(store, false) {
                    Ok(res) => self.align_result = res,
                    Err(e) => {
                        let name = &store.main_branch;
                        eprintln!("aigit: 没能对齐分支 {name} 和主干：{}", e.message);
                    }
                }
                self.main_stamp = Some(read_main_stamp(store));
            }
        } else {
            self.main_stamp = None;
        }
        if wt_changed {
            if let Err(e) = workdir::close_gone(store) {
                eprintln!("aigit: 没能结束工作目录已经不在的改动：{}", e.message);
            }
            self.worktree_stamp = Some(cur_wt);
        }

        Ok(self.store.as_ref().expect("opened center"))
    }

    /// Single unified post-command / post-stream-line finish step:
    /// 1. Kick the queue/spread runner if queue work is due or `spread_seen != main`.
    /// 2. Kick event delivery if on-event plugins have undelivered events.
    /// 3. Flush accumulated `refresh_errors` and `dropped` notices to stderr.
    pub fn finish(&mut self, opts: FinishOpts) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        // Before plugins are kicked: an overdue alarm raised here is theirs too.
        if !opts.queue_run && !opts.is_hook {
            workdir::kick_runner(store);
        }
        if !opts.handing_events && !opts.is_hook {
            plugin::kick(store, &self.on_event_names);
        }
        for error in store.take_refresh_errors() {
            eprintln!("aigit: 没能重算冲突：{}", error.message);
        }
        for said in store.take_dropped() {
            if let Some(text) = mainhook::dropped_text(store, &said) {
                eprintln!("{text}");
            }
        }
    }

    fn reset(&mut self) {
        self.store = None;
        self.db_id = None;
        self.config_stamp = None;
        self.main_stamp = None;
        self.worktree_stamp = None;
        self.on_event_names.clear();
        self.align_result = mirror::AlignResult::default();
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

fn read_config_stamp(store: &Store, global_paths: &[PathBuf]) -> Vec<Option<FileStamp>> {
    let mut stamps = Vec::with_capacity(4 + global_paths.len());
    stamps.push(platform::file_stamp(&store.git.common.join("config")));
    stamps.push(platform::file_stamp(
        &store.git.common.join("info").join("attributes"),
    ));
    stamps.push(platform::file_stamp(&store.dir.join("hooks")));
    stamps.push(platform::file_stamp(
        &store.dir.join("hooks").join(plugin::POINT),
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

fn read_main_stamp(store: &Store) -> MainStamp {
    let branch_ref = format!("refs/heads/{}", store.main_branch);
    MainStamp {
        main: read_ref_snap(&store.git.common, MAIN),
        branch: read_ref_snap(&store.git.common, &branch_ref),
    }
}

fn read_worktree_stamp(store: &Store) -> WorktreeStamp {
    let common = &store.git.common;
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
