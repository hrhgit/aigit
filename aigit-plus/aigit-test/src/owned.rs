//! One command owns one process group and one temporary directory.
//! Checkout files, shared build caches and unrelated processes are never swept.

mod hold;

use self::hold::ExecHold;
use crate::{Error, Result, compare, narrow, platform, schedule, shadow};
use aigit_plugin_kit::hash::sha256_hex;
use aigit_plugin_kit::platform::ProcessGroupChild;
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};
use tempfile::{Builder, TempDir};

pub(crate) enum End {
    Exited(ExitStatus),
    Timeout,
    Interrupted(i32),
}

pub(crate) enum Source<'a> {
    Exec,
    Local,
    Worker(&'a Path),
}

pub(crate) fn run(
    cmd: Command,
    source: Source<'_>,
    timeout: Option<Duration>,
    description: String,
    commit: Option<&str>,
    record: impl FnMut(Option<u32>) -> Result<()>,
) -> Result<End> {
    run_observed(
        cmd,
        source,
        timeout,
        description,
        commit,
        record,
        &mut Observers::default(),
    )
}

/// Look at the files before and after a command, without a say in it.
#[derive(Default)]
struct Observers<'a> {
    compare: Option<compare::Observation<'a>>,
    shadow: Option<shadow::Watch>,
}

fn run_observed(
    mut cmd: Command,
    source: Source<'_>,
    timeout: Option<Duration>,
    description: String,
    commit: Option<&str>,
    mut record: impl FnMut(Option<u32>) -> Result<()>,
    observers: &mut Observers<'_>,
) -> Result<End> {
    let directory = cmd
        .get_current_dir()
        .expect("test command has a directory")
        .to_owned();
    let _scope = if schedule::registered() {
        None
    } else {
        match schedule::enter(&directory, "test", commit, Some(description.clone()))? {
            schedule::Admission::Ready(scope) => scope,
            schedule::Admission::Interrupted(signal) => return Ok(End::Interrupted(signal)),
        }
    };
    // A queued interruption or a failed spawn also invalidates a partial
    // multi-command measurement, even before there is a child to publish.
    let mut activity = schedule::Activity::default();
    let interrupts = platform::Interrupts::install()?;
    crate::remote::check_stop()?;
    if let Some(signal) = schedule::before_command(&cmd, &description, &interrupts)? {
        return Ok(End::Interrupted(signal));
    }
    let scratch = scratch_dir(match source {
        Source::Worker(state_dir) => Some(state_dir),
        Source::Exec | Source::Local => None,
    })?;
    let mut hold = match source {
        Source::Exec => ExecHold::acquire(&directory, scratch.path())?,
        _ => None,
    };
    if let Some(shadow) = &mut observers.shadow {
        shadow.settle();
    }
    if let Some(observation) = &mut observers.compare {
        observation.begin(&cmd);
        if let Some(hold) = &mut hold {
            hold.renew_if_due();
        }
    }
    for name in ["TMPDIR", "TMP", "TEMP"] {
        cmd.env(name, scratch.path());
    }
    schedule::pass_to(&mut cmd);
    let mut child = platform::spawn(&mut cmd)
        .map_err(|e| Error::new("exec", format!("无法启动测试命令：{e}")))?;
    let started = Instant::now();
    drop(cmd);
    let result = record(Some(child.id()))
        .and_then(|()| activity.start(&directory, description, commit, child.id()))
        .and_then(|()| wait(&mut child, timeout, &interrupts, hold.as_mut()));
    let elapsed = started.elapsed();

    // The exit status is the command's. Reclaim its remaining children before
    // forgetting the group or removing any of their temporary files.
    child.finish(platform::TERM_GRACE)?;
    scratch.close()?;
    record(None)?;
    if let Some(signal) = interrupts.received() {
        return Ok(End::Interrupted(signal));
    }
    if let Ok(End::Exited(status)) = &result
        && status.code().is_some_and(|code| !matches!(code, 126 | 127))
    {
        activity.completed(elapsed);
    }
    if let Ok(End::Exited(status)) = &result {
        let code = platform::exit_code(*status);
        if let Some(shadow) = &mut observers.shadow {
            shadow.finish(code, elapsed);
        }
        if let Some(observation) = &mut observers.compare {
            observation.finish(code, elapsed);
        }
    }
    drop(hold);
    result
}

fn wait(
    child: &mut ProcessGroupChild,
    timeout: Option<Duration>,
    interrupts: &platform::Interrupts,
    mut hold: Option<&mut ExecHold>,
) -> Result<End> {
    let started = Instant::now();
    let mut poll = Duration::from_millis(2);
    let mut priority = schedule::priority::Priority::new(child.id());
    loop {
        if crate::remote::cancelled() {
            return Ok(End::Interrupted(0));
        }
        if let Some(signal) = interrupts.received() {
            return Ok(End::Interrupted(signal));
        }
        if let Some(status) = child.try_wait()? {
            return Ok(End::Exited(status));
        }
        if let Some(hold) = &mut hold {
            hold.renew_if_due();
        }
        priority.update(started.elapsed());
        let sleep = match timeout {
            Some(limit) => match limit.checked_sub(started.elapsed()) {
                Some(left) => poll.min(left),
                None => return Ok(End::Timeout),
            },
            None => poll,
        };
        std::thread::sleep(sleep);
        poll = (poll * 2).min(Duration::from_millis(50));
    }
}

/// The directory is outside every repository: inside one, the programs under
/// test would take that repository for their own.
///
/// Local commands can run concurrently, so each gets a fresh random name. A
/// worker is the only one of its repository, and its directory has to be found
/// again after the worker was killed, so the name is made from the two.
fn scratch_dir(state_dir: Option<&Path>) -> io::Result<TempDir> {
    match state_dir {
        Some(dir) => {
            let pid = std::process::id();
            recover(dir, pid)?;
            Builder::new()
                .prefix(&scratch_name(dir, pid))
                .rand_bytes(0)
                .tempdir()
        }
        None => Builder::new().prefix("ait-").tempdir(),
    }
}

fn scratch_name(state_dir: &Path, pid: u32) -> String {
    let repo = sha256_hex(state_dir.as_os_str().as_encoded_bytes());
    format!("ait-{}-{pid}", &repo[..12])
}

/// Remove what a killed worker of this repository left behind.
pub(crate) fn recover(state_dir: &Path, pid: u32) -> io::Result<()> {
    match std::fs::remove_dir_all(std::env::temp_dir().join(scratch_name(state_dir, pid))) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Run an uncommitted working-tree test without publishing a trunk result.
/// Its stdout/stderr and exit code stay with the caller.
pub fn exec(
    dir: &Path,
    argv: &[OsString],
    json: bool,
    options: Option<compare::Options<'_>>,
    cut: Option<&narrow::Cut>,
) -> Result<i32> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| Error::new("usage", "缺少测试命令"))?;
    let mut cmd = Command::new(program);
    cmd.args(args);
    #[cfg(target_os = "macos")]
    if !schedule::nested()
        && options.is_none()
        && ((program == "cargo" && args.first().is_some_and(|a| a == "test" || a == "nextest"))
            || program == "cargo-nextest")
        && dir.join(".aigit/warm").is_file()
    {
        cmd = Command::new("sh");
        cmd.arg(".aigit/warm").args(argv);
    }
    let mut cmd = platform::prepare(cmd)?;
    cmd.current_dir(dir);
    aigit_plugin_kit::test_env::isolate_test_env(&mut cmd);
    if json {
        cmd.stdout(std::io::stderr());
    }
    let description = schedule::render_args(argv.iter().map(OsString::as_os_str));
    let mut observers = Observers {
        compare: options.map(|options| compare::Observation::new(dir, argv, options)),
        shadow: shadow::Watch::begin(dir, argv, &cmd),
    };
    let code = match run_observed(
        cmd,
        Source::Exec,
        None,
        description,
        None,
        |_| Ok(()),
        &mut observers,
    )? {
        End::Exited(status) => platform::exit_code(status),
        End::Interrupted(signal) => 128 + signal,
        End::Timeout => unreachable!("local commands have no deadline"),
    };
    // 外层还在跑时，它的程序可能正要用，留给外层去清。
    if !schedule::nested()
        && let Some((root, target)) = schedule::own_target(dir, argv)
    {
        crate::trim::after_build(&root, &target);
    }
    if let Some(shadow) = observers.shadow {
        shadow.save();
    }
    let observation = observers.compare;
    if json {
        let mut reply = serde_json::json!({"ok": true, "passed": code == 0, "exit_code": code});
        if let Some(observation) = observation {
            reply["comparison"] = serde_json::to_value(observation.report)?;
        }
        if let Some(cut) = cut {
            reply["narrowed"] = serde_json::to_value(cut)?;
        }
        aigit_plugin_kit::out::line(reply);
    } else if let Some(observation) = observation {
        observation.report.show();
    }
    if let Some(cut) = cut {
        eprintln!("{}", cut.after(code == 0));
    }
    Ok(code)
}
