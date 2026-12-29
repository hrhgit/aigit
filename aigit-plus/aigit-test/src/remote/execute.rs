use super::{Job, State, current, update};
use crate::config::Config;
use crate::engine::{RunOpts, RunReport, UnitSummary};
use crate::git::Repo;
use crate::records::{Attempt, Invocation};
use crate::runner::{self, RunEnv};
use crate::state::WorkerLock;
use crate::{Error, Result, err, now, platform, schedule, shared, worker};
use std::{cell::RefCell, fs, path::PathBuf};

// 每个远程测试后台进程只按次运行一条命令。由执行测试的线程检查这次
// 请求自己的停止标记，沿用本机中断时的进程组和临时目录回收流程。
thread_local! {
    static STOP: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

fn marker(repo: &Repo, job: &Job) -> PathBuf {
    repo.state_dir
        .join("remote")
        .join(format!("stop-{}", job.id))
}

pub(super) fn signal(repo: &Repo, job: &Job) -> Result<()> {
    fs::write(marker(repo, job), b"")?;
    Ok(())
}

pub(crate) fn cancelled() -> bool {
    STOP.with_borrow(|path| path.as_ref().is_some_and(|p| p.exists()))
}

pub(crate) fn check_stop() -> Result<()> {
    if cancelled() {
        return err("stopped", "已请求停止这项测试");
    }
    Ok(())
}

fn execute(repo: &Repo, job: &mut Job) -> Result<RunReport> {
    let _slot = match schedule::enter_remote(
        &repo.common_dir,
        &job.commit,
        job.agent.clone(),
        job.submitted_at_ms(),
        job.all,
        job.fresh,
    )? {
        schedule::Admission::Ready(slot) => slot,
        schedule::Admission::Interrupted(signal) => return Err(schedule::interrupted(signal)),
    };
    check_stop()?;
    job.state = State::Running;
    job.started = Some(now());
    update(repo, |data| {
        let row = data.jobs.get_mut(&job.id).unwrap();
        if row.stop_requested {
            return err("stopped", "已请求停止这项测试");
        }
        *row = job.clone();
        Ok(())
    })?;
    let opts = RunOpts {
        force_all: job.all,
        fresh: job.fresh,
        ..Default::default()
    };
    worker::run_requested(repo, opts, Some((&job.commit, &mut job.attempts)))
}

fn run(repo: &Repo, mut job: Job) -> Result<()> {
    let path = marker(repo, &job);
    STOP.set(Some(path.clone()));
    let outcome = execute(repo, &mut job);
    STOP.set(None);
    update(repo, |data| {
        let row = data.jobs.get_mut(&job.id).unwrap();
        row.ended = Some(now());
        row.attempts = job.attempts;
        match outcome {
            Ok(report) => {
                row.state = match report.exit_code() {
                    0 => State::Passed,
                    1 => State::Failed,
                    _ => State::NotTested,
                };
                row.result = Some(serde_json::to_value(report)?);
            }
            Err(error) => {
                row.state = if row.stop_requested
                    && (error.is_code("stopped") || error.is_code("interrupted"))
                {
                    State::Stopped
                } else if error.is_code("interrupted") {
                    State::Interrupted
                } else {
                    State::NotTested
                };
                row.result = Some(error.to_json());
            }
        }
        Ok(())
    })?;
    let _ = fs::remove_file(path);
    Ok(())
}

// 同一条请求可能反复收到。进程中断后锁会释放，已经开始执行的命令标为
// 中断，由发起方决定是否再测。未开始的继续排队。
pub fn work(repo: &Repo) -> Result<()> {
    let me = shared::own_machine(repo)?;
    let dir = repo.state_dir.join("remote");
    let Some(lock) = WorkerLock::try_acquire(&dir)? else {
        return Ok(());
    };
    loop {
        let next = update(repo, |data| {
            for job in data
                .jobs
                .values_mut()
                .filter(|j| j.on == me && !j.state.done())
            {
                if job.stop_requested || job.state == State::Running {
                    job.state = if job.stop_requested {
                        State::Stopped
                    } else {
                        State::Interrupted
                    };
                    job.ended = Some(now());
                    let _ = fs::remove_file(marker(repo, job));
                }
            }
            Ok(data
                .jobs
                .values()
                .filter(|j| j.on == me && j.state == State::Queued)
                .min_by_key(|j| j.submitted_at_ms())
                .cloned())
        })?;
        let Some(job) = next else { break };
        run(repo, job)?;
    }
    drop(lock);
    if current(repo)?
        .jobs
        .values()
        .any(|j| j.on == me && j.state == State::Queued)
    {
        super::wake(repo, &me)?;
    }
    Ok(())
}

// 指定机器平时只接收共享结论，或排到时主干已经前进。按原提交在另一个
// 检出里运行，结果只交给本次请求，避免替换当前主干的结论。
pub(crate) fn isolated(
    repo: &Repo,
    config: &Config,
    commit: &str,
    opts: RunOpts,
    attempts: &mut Vec<Attempt>,
) -> Result<RunReport> {
    if repo.commit(commit)?.as_deref() != Some(commit) {
        return Err(Error::new("missing_commit", "运行机尚未收到这次提交"));
    }
    let dir = repo.state_dir.join("remote/work");
    repo.checkout_into(&dir, commit)?;
    let mut units = Vec::new();
    for unit in config.required(opts.force_all) {
        check_stop()?;
        let spec = Invocation {
            sequence: 0,
            main: commit,
            phase: "remote",
            command: &unit.cmd,
            blocks: &[&unit.key],
        };
        let env = RunEnv {
            command: Some(&unit.cmd),
            invocation: Some(spec),
            commit,
            block_name: &unit.name,
            jobs: config.jobs,
            vars: &config.env,
            build_env: None,
            timeout_secs: config.timeout_secs,
            clean: false,
            diagnostics: false,
            fast: false,
        };
        let outcome = runner::execute_command(
            platform::shell_command(&unit.cmd),
            &dir,
            &repo.state_dir,
            &env,
            |_| Ok(()),
        )?;
        let attempt = outcome.attempt.as_deref().unwrap();
        units.push(UnitSummary {
            block: unit.name,
            state: attempt.state.clone(),
            cached: false,
            timed_out: outcome.timed_out,
            not_run: outcome.not_run,
            culprit: None,
            failed_tests: attempt.failed_tests.clone(),
            report_error: outcome.report_error,
            unverified: !attempt.complete,
        });
        attempts.push(attempt.clone());
    }
    Ok(RunReport {
        ok: true,
        skipped: false,
        passed: units.iter().all(|u| u.state == "pass"),
        commit: Some(commit.into()),
        units,
        note: None,
        shared: None,
        notice: Some("按指定提交独立测试，结果只用于这项请求".into()),
    })
}
