//! Per-user admission and visibility for commands from any test repository.
//! Liveness is an OS lock, so an exited controller cannot keep a place in line.

mod resource;
mod settings;
#[cfg(test)]
mod tests;

use self::resource::{Resource, can_start};
use crate::state::WorkerLock;
use crate::{Error, Result, platform};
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

#[derive(Serialize)]
pub struct Report {
    ok: bool,
    limit: usize,
    jobs: Vec<Job>,
}

impl Report {
    pub fn text(&self) -> String {
        let mut lines = vec![match self.limit {
            0 => "本机测试并发不限".to_owned(),
            limit => format!("本机最多同时运行 {limit} 路测试"),
        }];
        if self.jobs.is_empty() {
            lines.push("没有已登记的测试命令".into());
        }
        for job in &self.jobs {
            let state = match job.state {
                State::Waiting if job.waiting_for_shared_check => "等候同一快检",
                State::Waiting => "等候",
                State::Running => "运行",
            };
            let commit = job.requested_commit.as_deref().map(crate::git::short_id);
            let source = commit.map_or_else(
                || job.source.clone(),
                |commit| format!("{} {commit}", job.source),
            );
            lines.push(format!("{state}  {}  {source}  {}", job.pid, job.directory));
            if let Some(execution) = &job.command {
                lines.push(format!(
                    "  {}  {}  {}",
                    execution.pid,
                    execution
                        .commit
                        .as_deref()
                        .map(crate::git::short_id)
                        .unwrap_or_default(),
                    execution.command
                ));
            } else if let Some(command) = &job.requested_command {
                lines.push(format!("  {command}"));
            }
        }
        lines.join("\n")
    }
}

pub fn report(limit: Option<usize>) -> Result<Report> {
    let home = home().ok_or_else(|| crate::Error::new("home", "找不到用户目录"))?;
    if let Some(limit) = limit {
        settings::set(&home, limit)?;
    }
    let jobs = if home.join("jobs").try_exists()? {
        let _admission = admission(&home)?;
        live_jobs(&home)?
    } else {
        Vec::new()
    };
    Ok(Report {
        ok: true,
        limit: settings::Limit::default().read(&home)?,
        jobs,
    })
}

struct Registration {
    home: PathBuf,
    limit: settings::Limit,
    file: PathBuf,
    job: Job,
}

impl Registration {
    fn save(&self) -> Result<()> {
        fsutil::write_private_atomic(&self.file, &serde_json::to_vec(&self.job)?, false, false)?;
        Ok(())
    }

    /// Both initial admission and changing resources use the original ticket.
    /// Publish the released slot before dropping jobs.lock to sleep.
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
            if can_start(&self.job, &jobs, self.limit.read(&self.home)?)? {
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
        let lock = admission(&self.home)?;
        let jobs = live_jobs(&self.home)?;
        self.job.resource = Some(resource);
        self.wait(lock, jobs, interrupts)
    }
}

pub struct Scope {
    _live: FileLock,
    _dir: TempDir,
}

impl Drop for Scope {
    fn drop(&mut self) {
        CURRENT.with(|current| current.borrow_mut().take());
    }
}

pub enum Admission {
    Ready(Option<Scope>),
    Interrupted(i32),
}

pub fn enter_command(
    dir: &Path,
    source: &str,
    commit: Option<&str>,
    argv: Option<&[OsString]>,
) -> Result<Admission> {
    let resource = Resource::initial(dir, source, argv)?;
    let command = argv.map(|args| render_args(args.iter().map(OsString::as_os_str)));
    register(dir, source, commit, command, resource)
}

pub fn enter(
    dir: &Path,
    source: &str,
    commit: Option<&str>,
    command: Option<String>,
) -> Result<Admission> {
    register(dir, source, commit, command, None)
}

fn register(
    dir: &Path,
    source: &str,
    commit: Option<&str>,
    command: Option<String>,
    resource: Option<Resource>,
) -> Result<Admission> {
    let Some(home) = home() else {
        return Ok(Admission::Ready(None));
    };
    debug_assert!(
        !registered(),
        "test scheduling scopes do not nest in one process"
    );
    let interrupts = platform::Interrupts::install()?;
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
    let parent_id = std::env::var(PARENT_ENV).ok();
    let parent = jobs
        .iter()
        .find(|job| parent_id.as_deref() == Some(&job.id) && job.state == State::Running);
    let mut registration = Registration {
        home,
        limit: settings::Limit::default(),
        file: slot.path().join("job.json"),
        job: Job {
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
        return Ok(Admission::Interrupted(signal));
    }
    CURRENT.with(|current| current.replace(Some(registration)));
    Ok(Admission::Ready(Some(Scope {
        _live: live,
        _dir: slot,
    })))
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
/// between, give back the slot and try again through the same queue.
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

pub(crate) struct Activity;

impl Activity {
    pub(crate) fn start(
        directory: &Path,
        command: String,
        commit: Option<&str>,
        pid: u32,
    ) -> Result<Self> {
        CURRENT.with_borrow_mut(|current| {
            if let Some(entry) = current {
                entry.job.command = Some(Execution {
                    directory: directory.to_string_lossy().into_owned(),
                    command,
                    commit: commit.map(str::to_owned),
                    pid,
                });
                entry.save()?;
            }
            Ok::<_, crate::Error>(())
        })?;
        Ok(Self)
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        CURRENT.with_borrow_mut(|current| {
            if let Some(entry) = current {
                entry.job.command = None;
                entry.job.resource = None;
                let _ = entry.save();
            }
        });
    }
}
