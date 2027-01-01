//! One replaceable wake-v1 request per directory. The lock covers handoff only.
//! A worker always discovers actual work from the current state, including
//! changes after its launch. Never use this for individual events or verdicts.
use aigit_core::error::Result;
use aigit_core::platform;
use serde::{Deserialize, Serialize};
use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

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

/// Only a locally launched worker can take over the caller's event delivery.
pub(crate) fn handoff(
    dir: &Path,
    key: String,
    launch: impl FnOnce() -> std::io::Result<u32>,
) -> Result<bool> {
    fs::create_dir_all(dir)?;
    let _guard = lock(dir)?;
    let previous = read_job(dir)?;
    if let Some(job) = &previous
        && job.key == key
        && platform::process_alive(job.pid)
    {
        return Ok(false);
    }
    if can_delegate(dir) {
        if !previous.is_some_and(|job| job.pid == 0 && job.key == key) {
            write_job(dir, Job { key, pid: 0 })?;
        }
        // A posted request cannot take over delivery of the caller's events.
        return Ok(false);
    }
    let pid = match launch() {
        Ok(pid) => pid,
        Err(error) => {
            complain!("aigit: 没能启动队列处理程序：{error}");
            return Ok(false);
        }
    };
    if let Err(error) = write_job(dir, Job { key, pid }) {
        // The child already exists. Losing a scheduling hint may cost a
        // duplicate on the next wake, but must not launch it twice now.
        complain!("aigit: 无法登记跟进程序：{error}");
    }
    Ok(true)
}

/// A late worker must not withdraw its successor’s job. A killed worker
/// leaves its PID, checked for liveness on the next request.
pub(crate) fn retire(dir: &Path) {
    let Ok(_guard) = lock(dir) else { return };
    if let Ok(Some(job)) = read_job(dir)
        && job.pid == std::process::id()
        && let Err(error) = fs::remove_file(dir.join("job.json"))
    {
        complain!("aigit: 无法清除跟进登记：{error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn wake_handoff_keeps_pending_and_replacement_jobs() {
        let sample: Value = serde_json::from_str(include_str!(
            "../../../../aigit-plus/aigit-plugin-kit/samples/wake.json"
        ))
        .unwrap();
        let _: Ready = serde_json::from_value(sample["owner"].clone()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let job = path.join("job.json");
        let waiting: Job = serde_json::from_value(sample["waiting"].clone()).unwrap();
        let mut replacement: Job = serde_json::from_value(sample["started"].clone()).unwrap();
        assert_eq!(waiting.pid, 0);
        assert!(replacement.pid > 0);
        assert_eq!(waiting.key, replacement.key);
        write_job(path, waiting).unwrap();
        retire(path);
        assert_eq!(
            serde_json::to_value(read_job(path).unwrap().unwrap()).unwrap(),
            sample["waiting"]
        );

        replacement.pid = std::process::id() + 1;
        write_job(path, replacement).unwrap();
        retire(path);
        assert_eq!(read_job(path).unwrap().unwrap().pid, std::process::id() + 1);

        let key = "next".to_owned();
        write_job(
            path,
            Job {
                key: key.clone(),
                pid: std::process::id(),
            },
        )
        .unwrap();
        assert!(!handoff(path, key, || panic!("duplicate launch")).unwrap());
        retire(path);
        assert!(!job.exists());
    }
}
