//! Per-call scratch file allocation, RAII cleanup, and orphan sweeping under `<data_dir>/tmp/`.
use aigit_core::error::Result;
use aigit_core::names::{check_plain, plain};
use aigit_core::platform;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(1);

/// Where a run keeps what goes in and comes out in `<data_dir>/tmp/`.
pub(crate) fn scratch(data_dir: &Path, name: &str) -> Result<PathBuf> {
    let dir = data_dir.join("tmp");
    fs::create_dir_all(&dir)?;
    Ok(dir.join(name))
}

/// Allocate a safe per-call scratch base path `<data_dir>/tmp/<tag>-<pid>-<seq>`,
/// distinct across concurrent calls in the same process and across live processes.
pub(crate) fn unique_scratch(data_dir: &Path, tag: &str) -> Result<PathBuf> {
    check_plain("临时文件前缀", tag)?;
    let seq = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
    scratch(data_dir, &format!("{tag}-{}-{seq}", std::process::id()))
}

/// Remove orphaned scratch files matching `prefix` older than `older` from `<data_dir>/tmp/`.
pub(crate) fn sweep(data_dir: &Path, prefix: &str, older: Duration) {
    let Ok(list) = fs::read_dir(data_dir.join("tmp")) else {
        return;
    };
    for entry in list.flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(prefix);
        let age = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok());
        if ours && age.is_some_and(|age| age >= older) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Remove orphaned `<tag>-<pid>-<seq>.(in|out|err)` (and legacy `<tag>-<pid>.(in|out|err)`)
/// files in `<data_dir>/tmp/` whose owning process is no longer alive.
/// Files owned by live processes (including this process) and unrelated files are kept.
pub(crate) fn sweep_dead(data_dir: &Path, tag: &str) {
    let me = std::process::id();
    sweep_dead_with(data_dir, tag, |pid| {
        pid == me || platform::process_alive(pid)
    });
}

fn sweep_dead_with(data_dir: &Path, tag: &str, mut is_alive: impl FnMut(u32) -> bool) {
    if !plain(tag) {
        return;
    }
    let prefix = format!("{tag}-");
    let Ok(list) = fs::read_dir(data_dir.join("tmp")) else {
        return;
    };
    let mut alive_cache = HashMap::new();
    for entry in list.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(pid) = scratch_pid(name, &prefix) else {
            continue;
        };
        let alive = *alive_cache.entry(pid).or_insert_with(|| is_alive(pid));
        if !alive {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Parse the owner PID from `<prefix><pid>-<seq>.(in|out|err)` or legacy
/// `<prefix><pid>.(in|out|err)`.
fn scratch_pid(file_name: &str, prefix: &str) -> Option<u32> {
    let rest = file_name.strip_prefix(prefix)?;
    let stem = [".in", ".out", ".err"]
        .iter()
        .find_map(|ext| rest.strip_suffix(ext))?;
    let pid_str = match stem.split_once('-') {
        Some((pid, seq)) if !seq.is_empty() && seq.bytes().all(|b| b.is_ascii_digit()) => pid,
        Some(_) => return None,
        None => stem,
    };
    if pid_str.is_empty() || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    pid_str.parse::<u32>().ok().filter(|&pid| pid > 0)
}

/// Owned `.in`/`.out`/`.err` scratch paths removed automatically on drop.
pub(super) struct ScratchFiles {
    pub(super) inp: PathBuf,
    pub(super) out: PathBuf,
    pub(super) errf: PathBuf,
}

impl ScratchFiles {
    pub(super) fn for_base(base: &Path) -> Self {
        let file = |ending: &str| {
            let mut name = base.as_os_str().to_owned();
            name.push(ending);
            PathBuf::from(name)
        };
        Self {
            inp: file(".in"),
            out: file(".out"),
            errf: file(".err"),
        }
    }
}

impl Drop for ScratchFiles {
    fn drop(&mut self) {
        for p in [&self.inp, &self.out, &self.errf] {
            let _ = fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Ran, run};
    use super::*;
    use std::sync::Barrier;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "aigit-scratch-test-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn unique_scratch_allocates_distinct_safe_names_in_same_process() {
        let dir = TempDir::new("alloc");
        let a = unique_scratch(&dir.0, "follow").unwrap();
        let b = unique_scratch(&dir.0, "follow").unwrap();
        assert_ne!(a, b);
        assert_eq!(a.parent(), Some(dir.0.join("tmp").as_path()));
        assert_eq!(b.parent(), Some(dir.0.join("tmp").as_path()));

        let me = std::process::id();
        let prefix = format!("follow-{me}-");
        for path in [&a, &b] {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(name.starts_with(&prefix), "unexpected name: {name}");
            assert_eq!(scratch_pid(&format!("{name}.in"), "follow-"), Some(me));
        }

        for bad in ["", "../escape", "a/b", "a\\b", ".hidden", "-dash", "a b"] {
            assert!(unique_scratch(&dir.0, bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn sweep_dead_keeps_live_and_unrelated_and_removes_orphans() {
        let dir = TempDir::new("sweep");
        let tmp = dir.0.join("tmp");
        fs::create_dir_all(&tmp).unwrap();

        let me = std::process::id();
        let live_other = if me == 42_001 { 42_002 } else { 42_001 };
        let dead_pid = if me == 42_009 { 42_010 } else { 42_009 };

        let keep = [
            format!("follow-{me}-1.in"),
            format!("follow-{me}-1.out"),
            format!("follow-{live_other}-7.in"),
            format!("follow-{live_other}-7.out"),
            format!("follow-{live_other}-7.err"),
            format!("follow-{live_other}.in"),
            format!("event-sub-{dead_pid}.in"),
            "hook-0.out".to_string(),
            format!("follow-other-{dead_pid}-1.in"),
            "follow-0-1.in".to_string(),
            "follow-abc-1.in".to_string(),
            format!("follow-{dead_pid}-1.txt"),
        ];
        let remove = [
            format!("follow-{dead_pid}-1.in"),
            format!("follow-{dead_pid}-1.out"),
            format!("follow-{dead_pid}-1.err"),
            format!("follow-{dead_pid}.in"),
            format!("follow-{dead_pid}.out"),
        ];

        for name in keep.iter().chain(remove.iter()) {
            fs::write(tmp.join(name), "x").unwrap();
        }

        sweep_dead_with(&dir.0, "follow", |pid| pid == me || pid == live_other);

        for name in &keep {
            assert!(tmp.join(name).exists(), "should keep {name}");
        }
        for name in &remove {
            assert!(!tmp.join(name).exists(), "should remove {name}");
        }

        // Real `sweep_dead` keeps current live process's files and removes an exited child's orphan.
        let mut child = platform::shell_command("true").spawn().unwrap();
        let gone = child.id();
        let _ = child.wait();
        let real_orphan = format!("follow-{gone}-9.in");
        fs::write(tmp.join(&real_orphan), "x").unwrap();
        sweep_dead(&dir.0, "follow");
        assert!(tmp.join(format!("follow-{me}-1.in")).exists());
        assert!(tmp.join(format!("follow-{me}-1.out")).exists());
        assert!(!tmp.join(&real_orphan).exists());
    }

    #[test]
    fn concurrent_same_process_runs_do_not_clobber_each_other() {
        let dir = TempDir::new("concurrent");
        let barrier = Barrier::new(2);
        let outputs: Vec<(String, String)> = std::thread::scope(|scope| {
            let handles: Vec<_> = ["alpha", "beta"]
                .into_iter()
                .map(|tag| {
                    let data_dir = &dir.0;
                    let barrier = &barrier;
                    scope.spawn(move || {
                        sweep_dead(data_dir, "follow");
                        let base = unique_scratch(data_dir, "follow").unwrap();
                        barrier.wait();
                        let cmd = platform::shell_command(&format!(
                            "read line; printf '%s:{tag}\\n' \"$line\"; printf 'err:{tag}\\n' >&2"
                        ));
                        let ran = run(
                            cmd,
                            &base,
                            &format!("in-{tag}\n"),
                            Duration::from_secs(10),
                            &|| Ok(false),
                        )
                        .unwrap();
                        match ran {
                            Ran::Exited {
                                status,
                                stdout,
                                stderr,
                            } => {
                                assert!(status.success(), "{tag}: {status} {stderr}");
                                (stdout, stderr)
                            }
                            other => panic!(
                                "{tag}: unexpected outcome: {:?}",
                                other.failure(Duration::from_secs(10), 200)
                            ),
                        }
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        assert_eq!(
            outputs[0],
            ("in-alpha:alpha\n".to_string(), "err:alpha\n".to_string())
        );
        assert_eq!(
            outputs[1],
            ("in-beta:beta\n".to_string(), "err:beta\n".to_string())
        );

        let leftover: Vec<_> = fs::read_dir(dir.0.join("tmp"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(leftover.is_empty(), "leftover scratch files: {leftover:?}");
    }
}
