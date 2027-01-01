//! One replaceable request per center. Only the handoff holds the lock. A new
//! main, connection or released directory can run past a slow older callback.
//! The worker still discovers all work from Git and the normal follow tables.
use super::kick;
use crate::background;
use crate::center::Center;
use crate::follow::WalkNeed;
use aigit_core::error::Result;
use aigit_core::platform;
use serde::{Deserialize, Serialize};
use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Deserialize, Serialize)]
struct Job {
    key: String,
    // Zero requests a launch by the registered service. A positive PID
    // identifies the worker started by either the service or this CLI.
    pid: u32,
}

#[derive(Deserialize)]
struct Ready {
    pid: u32,
    exe: PathBuf,
    global: String,
    nosystem: String,
    home: String,
    xdg: String,
}

fn can_delegate(dir: &Path) -> bool {
    let Some(ready) = fs::read(dir.join("ready.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Ready>(&bytes).ok())
    else {
        return false;
    };
    // A daemon must use the requesting installation and local Git settings.
    // Never copy the caller's environment (including authentication) to disk.
    let same = |name: &str, value: &str| env::var_os(name).unwrap_or_default() == value;
    env::var_os("AIGIT_NO_SERVICE").is_none_or(|v| v != "1")
        && same("HOME", &ready.home)
        && same("XDG_CONFIG_HOME", &ready.xdg)
        && same("GIT_CONFIG_GLOBAL", &ready.global)
        && same("GIT_CONFIG_NOSYSTEM", &ready.nosystem)
        && ![
            "AIGIT_NO_LIB",
            "AIGIT_TEST_PAUSE",
            "AIGIT_FAILPOINT",
            "AIGIT_TEST_ERRORPOINT",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_LOCAL",
            "GIT_NAMESPACE",
            "GIT_SHALLOW_FILE",
            "GIT_GRAFT_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_REPLACE_REF_BASE",
        ]
        .iter()
        .any(|k| env::var_os(k).is_some())
        && platform::process_alive(ready.pid)
        && env::current_exe().is_ok_and(|exe| {
            exe == ready.exe
                || platform::file_identity(&exe)
                    .is_some_and(|id| platform::file_identity(&ready.exe) == Some(id))
        })
}

fn lock(dir: &Path) -> std::io::Result<File> {
    let file = platform::lock_at(&dir.join("dispatch.lock"))?;
    file.lock()?;
    Ok(file)
}

fn read_job(dir: &Path) -> Result<Option<Job>> {
    match fs::read(dir.join("job.json")) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn write_job(dir: &Path, job: Job) -> Result<()> {
    let tmp = dir.join("job.tmp");
    fs::write(&tmp, serde_json::to_vec(&job)?)?;
    fs::rename(tmp, dir.join("job.json"))?;
    Ok(())
}

fn handoff(center: &Center, main: &str, walk: WalkNeed, record_due: Option<i64>) -> Result<bool> {
    let key = serde_json::to_string(&(
        main,
        &center.main_branch,
        center.cli.follow_wake()?,
        walk,
        record_due,
    ))?;
    let dir = center.dir.join("cli/wake-v1");
    fs::create_dir_all(&dir)?;
    let _guard = lock(&dir)?;
    let previous = read_job(&dir)?;
    if let Some(job) = &previous
        && job.key == key
        && platform::process_alive(job.pid)
    {
        return Ok(false);
    }
    if can_delegate(&dir) {
        if !previous.is_some_and(|job| job.pid == 0 && job.key == key) {
            write_job(&dir, Job { key, pid: 0 })?;
        }
        // A posted request cannot take over delivery of the caller's events.
        return Ok(false);
    }
    let pid = match kick::launch(&center.git.common, &center.dir) {
        Ok(pid) => pid,
        Err(error) => {
            complain!("aigit: 没能启动队列处理程序：{error}");
            return Ok(false);
        }
    };
    if let Err(error) = write_job(&dir, Job { key, pid }) {
        // The child already exists. Losing a scheduling hint may cost a
        // duplicate on the next wake, but must not launch it twice now.
        complain!("aigit: 无法登记跟进程序：{error}");
    }
    Ok(true)
}

pub(super) fn dispatch(
    center: &Center,
    main: &str,
    walk: WalkNeed,
    record_due: Option<i64>,
) -> bool {
    if !aigit_core::git::local_config_unchanged() {
        return kick::spawn_runner(&center.git.common, &center.dir, false);
    }
    handoff(center, main, walk, record_due).unwrap_or_else(|error| {
        complain!("aigit: 无法交接跟进任务：{error}");
        kick::spawn_runner(&center.git.common, &center.dir, false)
    })
}

/// An older worker finishing late may never withdraw its successor's job.
/// A killed worker leaves its PID, checked for liveness on the next request.
pub(crate) fn retire(center: &Center) {
    if !background::on() {
        return;
    }
    let dir = center.dir.join("cli/wake-v1");
    let Ok(_guard) = lock(&dir) else { return };
    if let Ok(Some(job)) = read_job(&dir)
        && job.pid == std::process::id()
        && let Err(error) = fs::remove_file(dir.join("job.json"))
    {
        complain!("aigit: 无法清除跟进登记：{error}");
    }
}

// A background CLI process serves one center. Alignment runs before the
// parallel walk. If it blocks, or every worker is in an external program,
// a later wake must be able to start independent work even at the same main.
static WAITING: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct FollowWait;

impl FollowWait {
    pub(crate) fn enter(center: &Center, main_checkout: bool) -> Option<Self> {
        if !background::on() {
            return None;
        }
        let waiting = WAITING.fetch_add(1, Ordering::Relaxed) + 1;
        if main_checkout || waiting == crate::follow::WORKERS {
            retire(center);
        }
        Some(Self)
    }
}

impl Drop for FollowWait {
    fn drop(&mut self) {
        WAITING.fetch_sub(1, Ordering::Relaxed);
    }
}
