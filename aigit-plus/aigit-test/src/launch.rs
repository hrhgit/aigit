//! 命令都交给 `aigit-run` 跑。谁先跑、占目录、分 CPU、限时和收拾归它，这里只写清要什么，
//! 再读回它说的结果。约定见 `docs/plus/run.md`。

use crate::platform::{self, Interrupts};
use crate::{Error, Result};
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::platform::{ProcessGroupChild, invoked_exe};
use aigit_plugin_kit::plugin_path::PluginLocator;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

/// 它给里面的命令留的标记，说明外层是哪一项。
pub const PARENT_ENV: &str = "AIGIT_RUN_PARENT";

/// 它给每条命令换掉的临时目录，命令一结束就删。
const TEMP: [&str; 3] = ["TMPDIR", "TMP", "TEMP"];
/// 原来的临时目录加上这个前缀传进来。
const OUTSIDE: &str = "AIGIT_TEST_OUTSIDE_";

/// 本进程就是队列里的一项时，它的编号。
static OWN: OnceLock<OsString> = OnceLock::new();

/// 它停一条命令最多等 3.5 秒，要等它收拾完。
pub(crate) const STOP_GRACE: Duration = Duration::from_millis(5500);

pub(crate) type Env = BTreeMap<OsString, OsString>;

#[derive(Default)]
pub struct Request<'a> {
    /// 在 `aigit run jobs` 里显示的来源。
    pub source: &'a str,
    /// 跑的时候要独占的目录，只当名字用。
    pub needs: Option<PathBuf>,
    pub timeout: Option<Duration>,
    pub agent: Option<String>,
    pub submitted_at_ms: Option<u64>,
}

pub enum End {
    Exited {
        code: i32,
        /// 命令被这个信号结束，`code` 是 128 加它。
        signal: Option<i32>,
    },
    Timeout,
    Interrupted(i32),
}

pub(crate) struct Ended {
    pub(crate) end: End,
    /// 从启动到退出，不含排队。
    pub(crate) run_ms: Option<u64>,
}

#[derive(Deserialize)]
struct Answer {
    ok: bool,
    exit_code: Option<i32>,
    signal: Option<i32>,
    #[serde(default)]
    timed_out: bool,
    run_ms: Option<u64>,
    #[serde(default)]
    error: String,
    #[serde(default)]
    message: String,
}

/// 用户直接用的 `aigit-run`，环境和输入输出都原样给它。
pub fn aigit_run(dir: &Path) -> Result<Command> {
    let plugins = match Git::discover(dir, false) {
        Ok(git) => PluginLocator::load(&git),
        Err(_) => PluginLocator::default(),
    };
    let program = plugins.find("run").ok_or_else(|| {
        let message = "找不到 aigit-run，命令要由它排队执行。运行 aigit setup 装上";
        Error::new("no_aigit_run", message)
    })?;
    let mut run = Command::new(program);
    run.arg("-C").arg(dir);
    if let Some(id) = OWN.get() {
        run.env(PARENT_ENV, id);
    }
    Ok(run)
}

/// 命令会看到的环境：本进程的，加上命令自己改的。
pub(crate) fn environment(cmd: &Command) -> Env {
    let mut env: Env = std::env::vars_os().collect();
    for (name, value) in cmd.get_envs() {
        env.remove(name);
        if let Some(value) = value {
            env.insert(name.to_owned(), value.to_owned());
        }
    }
    env
}

/// 在另一次 `aigit run` 里面。
pub fn nested() -> bool {
    OWN.get().is_some() || std::env::var_os(PARENT_ENV).is_some_and(|id| !id.is_empty())
}

/// 用户让跑的这一次是哪个会话的。在里面的沿用外层那一项的，不用问。
pub fn agent(dir: &Path) -> Option<String> {
    (!nested())
        .then(|| aigit_plugin_kit::aigit::identity::current_agent(dir, None))
        .flatten()
}

/// 重新启动自己，这时已经排上了。`dir` 代替 `-C` 和当前目录。
pub fn itself(dir: &Path, args: impl IntoIterator<Item = OsString>) -> Result<Command> {
    let mut cmd = Command::new(invoked_exe()?);
    cmd.arg("--queued").arg(dir).args(args).current_dir(dir);
    for name in TEMP {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(format!("{OUTSIDE}{name}"), value);
        }
    }
    Ok(cmd)
}

/// 一轮结束后，它启动的后台进程和派出去的会话还在跑，不能带着这一轮的编号和临时目录。
/// 编号记下来，只给这一轮自己的命令。
///
/// # Safety
/// 要在启动别的线程之前调用。
pub unsafe fn step_out() {
    // SAFETY: 由调用方保证还没有别的线程。
    unsafe {
        for name in TEMP {
            let carried = format!("{OUTSIDE}{name}");
            match std::env::var_os(&carried) {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
            std::env::remove_var(carried);
        }
        if let Some(id) = std::env::var_os(PARENT_ENV) {
            let _ = OWN.set(id);
            std::env::remove_var(PARENT_ENV);
        }
    }
}

impl Request<'_> {
    /// 命令的环境另外给，`aigit-run` 自己仍用这里的：命令可能换了 HOME，队列不能跟着换。
    fn command(&self, cmd: &Command, env: &Env, result: Option<&Path>) -> Result<Command> {
        let dir = cmd.get_current_dir().expect("the command has a directory");
        let mut run = aigit_run(dir)?;
        run.args(["--as", self.source, "--env-stdin"]);
        if let Some(needs) = &self.needs {
            run.arg("--needs").arg(needs);
        }
        if let Some(limit) = self.timeout {
            run.args(["--timeout", &limit.as_secs().to_string()]);
        }
        if let Some(at) = self.submitted_at_ms {
            run.args(["--submitted", &at.to_string()]);
        }
        if let Some(result) = result {
            run.arg("--result").arg(result);
        }
        match &self.agent {
            Some(agent) => run.env("AIGIT_AGENT", agent),
            None => run.env_remove("AIGIT_AGENT"),
        };
        let mut bytes = Vec::new();
        for (name, value) in env {
            bytes.extend_from_slice(name.as_encoded_bytes());
            bytes.push(b'=');
            bytes.extend_from_slice(value.as_encoded_bytes());
            bytes.push(0);
        }
        let mut file = tempfile::tempfile()?;
        file.write_all(&bytes)?;
        file.rewind()?;
        run.arg("--").arg(cmd.get_program()).args(cmd.get_args());
        run.stdin(file);
        Ok(run)
    }

    /// 换成这条命令，成功了不再回来。Windows 上陪它跑完，给出退出码。
    pub fn replace(&self, cmd: &Command) -> Result<i32> {
        let run = self.command(cmd, &environment(cmd), None)?;
        Ok(platform::replace(run)?)
    }

    /// 等它跑完，输出和环境都沿用自己的。
    pub fn run_to_end(&self, cmd: &Command) -> Result<End> {
        let ended = self.run(cmd, &environment(cmd), |_| Ok(()), |_| Ok(()))?;
        Ok(ended.end)
    }

    /// 等它跑完。`output` 定输出去哪，`record` 收到它的进程组号，收拾完再收到空的。
    pub(crate) fn run(
        &self,
        cmd: &Command,
        env: &Env,
        output: impl FnOnce(&mut Command) -> Result<()>,
        mut record: impl FnMut(Option<u32>) -> Result<()>,
    ) -> Result<Ended> {
        let result = tempfile::NamedTempFile::new()?.into_temp_path();
        let mut run = self.command(cmd, env, Some(&result))?;
        output(&mut run)?;
        let interrupts = Interrupts::install()?;
        crate::remote::check_stop()?;
        let mut child = ProcessGroupChild::spawn(&mut run)?;
        drop(run);
        let waited = record(Some(child.id())).and_then(|()| wait(&mut child, &interrupts));
        child.finish(STOP_GRACE)?;
        record(None)?;
        if let Some(signal) = interrupts.received() {
            return Ok(interrupted(signal));
        }
        if let Some(signal) = waited? {
            return Ok(interrupted(signal));
        }
        read(&std::fs::read(&result)?)
    }
}

fn interrupted(signal: i32) -> Ended {
    Ended {
        end: End::Interrupted(signal),
        run_ms: None,
    }
}

fn wait(child: &mut ProcessGroupChild, interrupts: &Interrupts) -> Result<Option<i32>> {
    let mut poll = Duration::from_millis(2);
    loop {
        if crate::remote::cancelled() {
            return Ok(Some(0));
        }
        if let Some(signal) = interrupts.received() {
            return Ok(Some(signal));
        }
        if child.try_wait()?.is_some() {
            return Ok(None);
        }
        std::thread::sleep(poll);
        poll = (poll * 2).min(Duration::from_millis(50));
    }
}

fn read(bytes: &[u8]) -> Result<Ended> {
    let Ok(said) = serde_json::from_slice::<Answer>(bytes) else {
        let message = "aigit-run 没有给出结果。它可能被强行停掉了，或者版本太旧";
        return Err(Error::new("no_result", message));
    };
    let end = match said.exit_code {
        _ if said.timed_out => End::Timeout,
        Some(code) if said.ok => End::Exited {
            code,
            signal: said.signal,
        },
        _ if said.error == "interrupted" => End::Interrupted(0),
        _ => return Err(Error::new(said.error, said.message)),
    };
    Ok(Ended {
        end,
        run_ms: said.run_ms,
    })
}
