//! Per-user admission and visibility for commands from any test repository.
//! There are no slots. A job starts once its directory and locks are free, and
//! `priority` shares the CPU among the running ones.
//! Liveness is an OS lock, so an exited controller cannot keep a place in line.

mod history;
pub(crate) mod priority;
mod report;
mod resource;
#[cfg(test)]
mod tests;
mod timing;

pub(crate) use self::history::open_db;
pub use self::report::{Report, report};
use self::resource::{Resource, can_start};
use self::timing::Timing;
pub(crate) use self::timing::now_ms;
use crate::state::WorkerLock;
use crate::{Error, Result, platform};
use aigit_plugin_kit::aigit::identity;
use aigit_plugin_kit::fsutil::{self, FileLock};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;

pub(crate) const PARENT_ENV: &str = "AIGIT_TEST_PARENT_JOB";
const WAIT: Duration = Duration::from_millis(100);

thread_local! {
    static CURRENT: RefCell<Option<Registration>> = const { RefCell::new(None) };
}

pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| aigit_plugin_kit::platform::home_dir().map(|p| p.join(".local/state")))
        .map(|p| p.join("aigit/test"))
}

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    id: String,
    parent: Option<String>,
    root: String,
    order: u64,
    pid: u32,
    directory: String,
    source: String,
    requested_commit: Option<String>,
    requested_command: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    submitted_at_ms: u64,
    #[serde(default)]
    estimated_ms: Option<u64>,
    #[serde(flatten)]
    timing: Timing,
    #[serde(default)]
    started: bool,
    state: State,
    resource: Option<Resource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    held_locks: Vec<Resource>,
    waiting_for_shared_check: bool,
    command: Option<Execution>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Waiting,
    Running,
}

#[derive(Clone, Serialize, Deserialize)]
struct Execution {
    directory: String,
    command: String,
    commit: Option<String>,
    pid: u32,
}

struct Registration {
    home: PathBuf,
    file: PathBuf,
    job: Job,
}

impl Registration {
    fn save(&self) -> Result<()> {
        fsutil::write_private_atomic(&self.file, &serde_json::to_vec(&self.job)?, false, false)?;
        Ok(())
    }

    /// Both initial admission and changing resources use the original ticket.
    /// Publish the released resource before dropping jobs.lock to sleep.
    fn wait(
        &mut self,
        mut lock: FileLock,
        mut jobs: Vec<Job>,
        interrupts: &platform::Interrupts,
    ) -> Result<Option<i32>> {
        let mut saved = false;
        loop {
            crate::remote::check_stop()?;
            if let Some(signal) = interrupts.received() {
                return Ok(Some(signal));
            }
            if can_start(&self.job, &jobs)? {
                self.job.timing.end_wait();
                self.job.started = true;
                self.job.state = State::Running;
                self.job.waiting_for_shared_check = false;
                self.save()?;
                return Ok(None);
            }
            if !saved {
                self.job.state = State::Waiting;
                self.job.waiting_for_shared_check =
                    matches!(self.job.resource, Some(Resource::Shared(_)));
                self.save()?;
                saved = true;
            }
            drop(lock);
            wait_for_change();
            lock = admission(&self.home)?;
            jobs = live_jobs(&self.home)?;
        }
    }

    fn request(
        &mut self,
        resource: Resource,
        interrupts: &platform::Interrupts,
    ) -> Result<Option<i32>> {
        self.job.timing.begin_wait();
        let lock = admission(&self.home)?;
        let jobs = live_jobs(&self.home)?;
        self.job.resource = Some(resource);
        self.wait(lock, jobs, interrupts)
    }
}

pub struct Scope {
    lease: Option<(FileLock, TempDir)>,
}

impl Drop for Scope {
    fn drop(&mut self) {
        // Leave the queue before touching the per-user duration database.
        drop(self.lease.take());
        if let Some(entry) = CURRENT.take() {
            entry.job.record(&entry.home);
        }
    }
}

pub enum Admission {
    Ready(Option<Scope>),
    Interrupted(i32),
}

pub fn run_options(all: bool, fresh: bool) -> Vec<OsString> {
    let mut flags = Vec::new();
    if all {
        flags.push("--all".into());
    }
    if fresh {
        flags.push("--fresh".into());
    }
    flags
}

struct Submission {
    agent: Option<String>,
    submitted_at_ms: u64,
}

pub(crate) fn enter_remote(
    dir: &Path,
    commit: &str,
    agent: Option<String>,
    submitted_at_ms: u64,
    all: bool,
    fresh: bool,
) -> Result<Admission> {
    register(
        dir,
        "remote",
        Some(commit),
        None,
        None,
        &run_options(all, fresh),
        Some(Submission {
            agent,
            submitted_at_ms,
        }),
    )
}

pub fn enter_command(
    dir: &Path,
    source: &str,
    commit: Option<&str>,
    argv: Option<&[OsString]>,
) -> Result<Admission> {
    let resource = Resource::initial(dir, source, argv)?;
    let args = argv.unwrap_or_default();
    let command = argv
        .filter(|_| source == "exec")
        .map(|args| render_args(args.iter().map(OsString::as_os_str)));
    register(dir, source, commit, command, resource, args, None)
}

pub fn enter(
    dir: &Path,
    source: &str,
    commit: Option<&str>,
    command: Option<String>,
) -> Result<Admission> {
    let args = command.as_ref().map(OsString::from);
    register(dir, source, commit, command, None, args.as_slice(), None)
}

fn register(
    dir: &Path,
    source: &str,
    commit: Option<&str>,
    command: Option<String>,
    resource: Option<Resource>,
    args: &[OsString],
    submission: Option<Submission>,
) -> Result<Admission> {
    let Some(home) = home() else {
        return Ok(Admission::Ready(None));
    };
    debug_assert!(
        !registered(),
        "test scheduling scopes do not nest in one process"
    );
    let interrupts = platform::Interrupts::install()?;
    let parent_id = std::env::var(PARENT_ENV).ok();
    let foreground = matches!(source, "exec" | "local" | "run" | "fast");
    let submitted_at_ms = submission
        .as_ref()
        .map_or_else(now_ms, |s| s.submitted_at_ms);
    let mut timing = Timing::new(dir, source, args);
    timing.begin_wait();
    // Only foreground commands query a host or inherit a parent's identity.
    // Detached workers can inherit the environment of an unrelated session.
    let mut agent = match submission {
        Some(request) => request.agent,
        None if foreground && parent_id.is_none() => identity::current_agent(dir, None),
        None => None,
    };
    let estimated_ms = if source == "local" {
        None
    } else {
        timing.estimate(&home)
    };
    let lock = admission(&home)?;
    let jobs = live_jobs(&home)?;
    let jobs_dir = home.join("jobs");
    fs::create_dir_all(&jobs_dir)?;
    let slot = tempfile::Builder::new()
        .prefix("job-")
        .tempdir_in(jobs_dir)?;
    let live = fsutil::lock_exclusive(&slot.path().join("live"))?;
    let id = slot
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let parent = jobs
        .iter()
        .find(|job| parent_id.as_deref() == Some(&job.id) && job.state == State::Running);
    if foreground && let Some(parent) = parent {
        agent = parent.agent.clone();
    }
    let mut registration = Registration {
        home,
        file: slot.path().join("job.json"),
        job: Job {
            agent,
            submitted_at_ms,
            estimated_ms,
            timing,
            started: false,
            state: State::Waiting,
            resource,
            held_locks: Vec::new(),
            parent: parent.map(|p| p.id.clone()),
            root: parent.map_or_else(|| id.clone(), |p| p.root.clone()),
            id,
            order: jobs.last().map_or(0, |job| job.order + 1),
            pid: std::process::id(),
            directory: dir.to_string_lossy().into_owned(),
            source: source.into(),
            requested_commit: commit.map(str::to_owned),
            requested_command: command,
            command: None,
            waiting_for_shared_check: false,
        },
    };
    if let Some(signal) = registration.wait(lock, jobs, &interrupts)? {
        drop((live, slot));
        registration.job.record(&registration.home);
        return Ok(Admission::Interrupted(signal));
    }
    CURRENT.with(|current| current.replace(Some(registration)));
    Ok(Admission::Ready(Some(Scope {
        lease: Some((live, slot)),
    })))
}

/// The actual local blocks are known only after the worktree has been read.
/// Resolve their estimate before competing for the first output directory.
pub(crate) fn local_selection<'a>(parts: impl Iterator<Item = &'a str>) {
    CURRENT.with_borrow_mut(|current| {
        if let Some(entry) = current {
            entry.job.timing.select(parts);
            entry.job.estimated_ms = entry.job.timing.estimate(&entry.home);
        }
    });
}

fn admission(home: &Path) -> io::Result<FileLock> {
    fsutil::lock_exclusive(&home.join("jobs.lock"))
}

fn live_jobs(home: &Path) -> Result<Vec<Job>> {
    let mut jobs = Vec::new();
    let files = match fs::read_dir(home.join("jobs")) {
        Ok(files) => files,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(jobs),
        Err(e) => return Err(e.into()),
    };
    for file in files {
        let file = file?;
        if !file.file_name().to_string_lossy().starts_with("job-") || !file.file_type()?.is_dir() {
            continue;
        }
        let path = file.path();
        if !fsutil::probe_lock_busy(&path.join("live"))? {
            match fs::remove_dir_all(&path) {
                Ok(()) => {}
                Err(e)
                    if e.kind() == io::ErrorKind::NotFound
                        || aigit_plugin_kit::platform::is_transient_fs_lock_error(&e) => {}
                Err(e) => return Err(e.into()),
            }
            continue;
        }
        match fs::read(path.join("job.json")) {
            Ok(bytes) => jobs.push(serde_json::from_slice::<Job>(&bytes)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    jobs.sort_by_key(|job| job.order);
    Ok(jobs)
}

pub(crate) fn interrupted(signal: i32) -> Error {
    Error::new("interrupted", format!("测试收到中断信号 {signal}"))
}

fn wait_for_change() {
    std::thread::sleep(WAIT);
}

pub(crate) fn registered() -> bool {
    CURRENT.with_borrow(Option::is_some)
}

pub fn render_args<'a>(args: impl IntoIterator<Item = &'a std::ffi::OsStr>) -> String {
    args.into_iter()
        .map(|arg| {
            let arg = arg.to_string_lossy();
            if arg.is_empty() || arg.chars().any(char::is_whitespace) {
                format!("{arg:?}")
            } else {
                arg.into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn pass_to(cmd: &mut Command) {
    CURRENT.with_borrow(|current| {
        if let Some(entry) = current {
            cmd.env(PARENT_ENV, &entry.job.id);
        } else {
            cmd.env_remove(PARENT_ENV);
        }
    });
}

/// 在另一次测试里面跑。
pub(crate) fn nested() -> bool {
    CURRENT.with_borrow(|current| {
        current.as_ref().map_or_else(
            || std::env::var_os(PARENT_ENV).is_some_and(|id| !id.is_empty()),
            |entry| entry.job.parent.is_some(),
        )
    })
}

/// 这条 Cargo 命令编到哪：工作目录根和它自己的 `target`。编到别处的不算，
/// 那里可能还有别的工作目录的结果。
pub(crate) fn own_target(dir: &Path, argv: &[OsString]) -> Option<(PathBuf, PathBuf)> {
    let Resource::Build(output) = Resource::initial(dir, "exec", Some(argv)).ok()?? else {
        return None;
    };
    let root = aigit_plugin_kit::git::discover_dirs(dir, false)
        .ok()?
        .worktree?;
    let target = root.join("target");
    (target.is_dir() && fsutil::dir_key(&target).to_string_lossy() == output)
        .then_some((root, target))
}

/// Same for the same command in any checkout of the repository.
pub(crate) fn test_key() -> Option<String> {
    CURRENT.with_borrow(|current| Some(current.as_ref()?.job.timing.test_key.clone()))
}

pub(crate) fn parent_job() -> Option<std::ffi::OsString> {
    CURRENT
        .with_borrow(|current| current.as_ref().map(|entry| entry.job.id.clone().into()))
        .or_else(|| std::env::var_os(PARENT_ENV))
}

pub(crate) fn before_command(
    cmd: &Command,
    description: &str,
    interrupts: &platform::Interrupts,
) -> Result<Option<i32>> {
    CURRENT.with_borrow_mut(|current| {
        if let Some(entry) = current
            && entry.job.source != "exec"
        {
            return entry.request(Resource::configured(cmd, description), interrupts);
        }
        Ok(None)
    })
}

pub(crate) fn worker_lock(dir: &Path) -> Result<WorkerLock> {
    acquire(Resource::Worker(dir.to_owned()), || {
        WorkerLock::try_acquire(dir)
    })
}

// Remember which locks a job actually owns when it queues for its next
// resource. The existing registration writes carry the list into the queue.
pub(crate) struct HeldLock {
    _file: FileLock,
    resource: Resource,
}

impl HeldLock {
    pub(crate) fn worker(file: FileLock, dir: &Path) -> Self {
        Self::new(file, Resource::Worker(dir.to_owned()))
    }

    fn new(file: FileLock, resource: Resource) -> Self {
        CURRENT.with_borrow_mut(|current| {
            if let Some(entry) = current {
                entry.job.held_locks.push(resource.clone());
            }
        });
        Self {
            _file: file,
            resource,
        }
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        CURRENT.with_borrow_mut(|current| {
            if let Some(entry) = current {
                entry.job.held_locks.retain(|lock| lock != &self.resource);
            }
        });
    }
}

pub(crate) fn shared_lock(path: &Path) -> Result<HeldLock> {
    let resource = Resource::Shared(path.to_owned());
    let file = acquire(resource.clone(), || Ok(fsutil::try_lock_exclusive(path)?))?;
    Ok(HeldLock::new(file, resource))
}

/// A successful probe is not ownership. If the actual lock is taken in
/// between, go back and try again through the same queue.
fn acquire<T>(resource: Resource, try_lock: impl Fn() -> Result<Option<T>>) -> Result<T> {
    let reserved = CURRENT.with_borrow(|current| {
        current
            .as_ref()
            .is_none_or(|entry| entry.job.resource.as_ref() == Some(&resource))
    });
    if reserved && let Some(lock) = try_lock()? {
        return Ok(lock);
    }
    let interrupts = platform::Interrupts::install()?;
    loop {
        crate::remote::check_stop()?;
        let signal = CURRENT.with_borrow_mut(|current| match current {
            Some(entry) => entry.request(resource.clone(), &interrupts),
            None => {
                wait_for_change();
                Ok(interrupts.received())
            }
        })?;
        if let Some(signal) = signal {
            return Err(interrupted(signal));
        }
        if let Some(lock) = try_lock()? {
            CURRENT.with_borrow_mut(|current| {
                if let Some(entry) = current {
                    entry.job.resource = None;
                    entry.save()?;
                }
                Ok::<_, Error>(())
            })?;
            return Ok(lock);
        }
    }
}

#[derive(Default)]
pub(crate) struct Activity {
    elapsed: Option<Duration>,
}

impl Activity {
    pub(crate) fn start(
        &mut self,
        directory: &Path,
        command: String,
        commit: Option<&str>,
        pid: u32,
    ) -> Result<()> {
        CURRENT.with_borrow_mut(|current| {
            if let Some(entry) = current {
                entry.job.timing.started_at_ms.get_or_insert_with(now_ms);
                entry.job.command = Some(Execution {
                    directory: directory.to_string_lossy().into_owned(),
                    command,
                    commit: commit.map(str::to_owned),
                    pid,
                });
                entry.save()?;
            }
            Ok(())
        })
    }

    pub(crate) fn completed(&mut self, elapsed: Duration) {
        self.elapsed = Some(elapsed);
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        CURRENT.with_borrow_mut(|current| {
            if let Some(entry) = current {
                entry.job.timing.observe(self.elapsed);
                if entry.job.command.take().is_some() {
                    entry.job.resource = None;
                    let _ = entry.save();
                }
            }
        });
    }
}
