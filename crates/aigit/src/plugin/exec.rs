//! Running external hook and plugin programs for `pre-land`, `on-event`,
//! `status`, and `followCommand`. Lives in the CLI layer; the kernel never
//! spawns external programs other than `git`.
mod scratch;

use super::{events, locate, pre_land};
use crate::center::Center;
use aigit_core::error::Result;
use aigit_core::{git, names as core_names, platform};
use scratch::ScratchFiles;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

use core_names::bad_name_message;
pub(super) use core_names::check_plain;
pub(crate) use core_names::plain;
pub(crate) use locate::plugin_paths;
pub(crate) use scratch::{scratch, sweep, sweep_dead, unique_scratch};

/// More output than this from a program, and it is stopped.
pub(super) const OUTPUT_MAX: u64 = 4 << 20;
const STEP: Duration = Duration::from_millis(20);
const FIRST_LOOK: Duration = Duration::from_millis(1);
const STOP_EVERY: Duration = Duration::from_millis(200);

/// Set for `pre-land` hook/plugin processes so callers know they run inside a pre-land check.
const IN_HOOK: &str = "AIGIT_HOOK";

/// Set for `status` plugin processes so calling `aigit status` inside does not recurse.
pub const IN_PLUGIN_STATUS: &str = "AIGIT_IN_PLUGIN_STATUS";

/// Structured category of an infrastructure or protocol failure running a hook/plugin.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum InfraKind {
    NotFound,
    BadConfig,
    Spawn,
    Timeout,
    Flood,
    BadAnswer,
    Crash,
    Infra,
}

impl InfraKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            InfraKind::NotFound => "not_found",
            InfraKind::BadConfig => "bad_config",
            InfraKind::Spawn => "spawn",
            InfraKind::Timeout => "timeout",
            InfraKind::Flood => "flood",
            InfraKind::BadAnswer => "bad_answer",
            InfraKind::Crash => "crash",
            InfraKind::Infra => "infra",
        }
    }
}

/// Why a hook or plugin program could not be located or prepared.
#[derive(Clone, Debug)]
pub(crate) struct Missing {
    pub(super) kind: InfraKind,
    pub(super) configured: bool,
    pub(crate) message: String,
}

/// One program to run at a point.
pub(crate) struct Program {
    /// "" for the file in `hooks/`; else the plugin's name, for `aigit-<name>`.
    pub(crate) name: String,
    /// Where it is, or why it cannot be run.
    pub(super) path: std::result::Result<PathBuf, Missing>,
}

/// Who there is for `point`, by name: "" for `hooks/<point>` if present, then
/// every unique name under `key` in config order.
pub(super) fn names_at(
    data_dir: &Path,
    git: &git::Git,
    point: &str,
    key: &str,
) -> Result<Vec<String>> {
    let mut found = vec![];
    if platform::find_hook(&data_dir.join("hooks"), point).is_some() {
        found.push(String::new());
    }
    for name in git.config_all(key)? {
        if !found.contains(&name) {
            found.push(name);
        }
    }
    Ok(found)
}

/// Who there is for `point`, by name: "" for `hooks/<point>` if present, then
/// every unique name under `key` in config order.
pub(super) fn names(center: &Center, point: &str, key: &str) -> Result<Vec<String>> {
    names_at(&center.dir, &center.git, point, key)
}

fn resolve_with_dirs(
    center: &Center,
    point: &str,
    key: &str,
    name: String,
    dirs: Option<&[PathBuf]>,
) -> Program {
    let path = if name.is_empty() {
        platform::find_hook(&center.dir.join("hooks"), point).ok_or_else(|| Missing {
            kind: InfraKind::NotFound,
            configured: false,
            message: format!("hooks/{point} 不见了"),
        })
    } else if !plain(&name) {
        Err(Missing {
            kind: InfraKind::BadConfig,
            configured: false,
            message: bad_name_message(&format!("配置 {key} 里的名字"), &name),
        })
    } else {
        let owned;
        let dirs = match dirs {
            Some(dirs) => dirs,
            None => {
                owned = locate::search_dirs_for(Some(&center.git));
                &owned
            }
        };
        locate::locate_with_dirs(Some(&center.git), &name, dirs).map_err(|mut why| {
            why.message = format!("{}（配置 {key} 里登记了 {name}）", why.message);
            why
        })
    };
    Program { name, path }
}

/// The programs for `point` (see `names`), each with where it is.
pub(crate) fn programs(center: &Center, point: &str, key: &str) -> Result<Vec<Program>> {
    let list = names(center, point, key)?;
    let dirs = if list.iter().any(|n| !n.is_empty() && plain(n)) {
        locate::search_dirs_for(Some(&center.git))
    } else {
        vec![]
    };
    Ok(list
        .into_iter()
        .map(|name| resolve_with_dirs(center, point, key, name, Some(&dirs)))
        .collect())
}

/// Resolve one specific program at `point` (`name == ""` for `hooks/<point>`,
/// else plugin `name` configured under `key`).
pub(super) fn resolve_one(center: &Center, point: &str, key: &str, name: &str) -> Program {
    resolve_with_dirs(center, point, key, name.to_string(), None)
}

/// How a program `name` (`""` for the hook file, else plugin name) is shown at `point`.
pub(super) fn shown_name(name: &str, point: &str) -> String {
    if name.is_empty() {
        format!("hooks/{point}")
    } else {
        format!("aigit-{name}")
    }
}

impl Program {
    pub(crate) fn executable(&self) -> Option<&Path> {
        self.path.as_deref().ok()
    }

    pub(super) fn shown(&self, point: &str) -> String {
        shown_name(&self.name, point)
    }

    pub(crate) fn command(
        &self,
        point: &str,
        called: Called,
        at: &Places,
    ) -> std::result::Result<Command, Missing> {
        self.command_with_locks(point, called, at, None)
    }

    pub(super) fn command_with_locks(
        &self,
        point: &str,
        called: Called,
        at: &Places,
        lock_env: Option<&str>,
    ) -> std::result::Result<Command, Missing> {
        let path = self.path.as_ref().map_err(Missing::clone)?;
        let mut cmd = platform::hook_command(path);
        if !self.name.is_empty() {
            cmd.arg(point);
        }
        called.prepare_inner(&mut cmd, at, lock_env);
        Ok(cmd)
    }
}

/// Where a repository's things are, for a program run for it.
#[derive(Clone, Debug)]
pub(crate) struct Places {
    pub(crate) data_dir: PathBuf,
    common: PathBuf,
}

impl Places {
    pub(crate) fn of(center: &Center) -> Places {
        Places {
            data_dir: center.dir.clone(),
            common: center.git.common.clone(),
        }
    }
}

/// How an external program is called (`docs/plugins/environment.md`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Called {
    /// Asked before a landing (entry lock held, `runner.lock` marks nested waits).
    PreLand,
    /// Told of events (holds only this subscriber's `.event.lock`).
    OnEvent,
    /// Asked how it stands, for `aigit status` (holds no locks).
    Status,
    /// Asked to bring main into a work directory's files (`aigit.followCommand`).
    Follow,
}

pub(crate) fn invoked_exe() -> Option<PathBuf> {
    let real = std::env::current_exe().ok()?;
    let arg0 = std::env::args_os().next();
    Some(resolve_exe_from(arg0.as_deref().map(Path::new), &real))
}

/// Prefer the invoked path (e.g. `<prefix>/current/bin/aigit`) over
/// `current_exe()`'s symlink-dereferenced target when both point to the same
/// file identity, so plugins and hooks survive symlink-based upgrades.
fn resolve_exe_from(arg0: Option<&Path>, real: &Path) -> PathBuf {
    let Some(real_id) = platform::file_identity(real) else {
        return real.to_path_buf();
    };
    if let Some(arg0) = arg0.filter(|a| !a.as_os_str().is_empty())
        && let Some(cand) = resolve_arg0(arg0)
        && platform::file_identity(&cand) == Some(real_id)
    {
        return cand;
    }
    real.to_path_buf()
}

fn resolve_arg0(arg0: &Path) -> Option<PathBuf> {
    if arg0.components().count() > 1 {
        let abs = std::path::absolute(arg0).ok()?;
        if abs.is_file() {
            return Some(abs);
        }
        let parent = abs.parent()?;
        let name = abs.file_name()?.to_str()?;
        platform::find_hook(parent, name)
    } else {
        platform::find_program_with(&[], arg0.to_str()?)
    }
}

/// Environment for an external subcommand `aigit [-C <dir>] <name> …`.
pub(super) fn as_command(cmd: &mut Command, switched_dir: bool) {
    if let Some(exe) = invoked_exe() {
        cmd.env("AIGIT_EXE", exe);
    }
    cmd.env_remove("AIGIT_DIR");
    if switched_dir {
        for key in git::LOCATION_VARS {
            cmd.env_remove(key);
        }
    }
}

impl Called {
    pub(crate) fn prepare(self, cmd: &mut Command, at: &Places) {
        self.prepare_inner(cmd, at, None);
    }

    fn prepare_inner(self, cmd: &mut Command, at: &Places, lock_env: Option<&str>) {
        if let Some(exe) = invoked_exe() {
            cmd.env("AIGIT_EXE", exe);
        }
        for key in git::LOCATION_VARS {
            cmd.env_remove(key);
        }
        cmd.env("AIGIT_DIR", &at.data_dir)
            .env_remove(IN_HOOK)
            .env_remove(git::NESTED)
            .env_remove(IN_PLUGIN_STATUS)
            .env_remove(platform::ENV);
        if let Some(held) = lock_env {
            cmd.env(platform::ENV, held);
        } else if let Some(held) = platform::export_env() {
            cmd.env(platform::ENV, held);
        }
        match self {
            Called::PreLand => {
                cmd.env("GIT_DIR", &at.common).env(IN_HOOK, pre_land::POINT);
            }
            Called::Status => {
                cmd.env(IN_PLUGIN_STATUS, "1");
            }
            Called::OnEvent | Called::Follow => {}
        }
    }
}

/// Resolve and invoke one `on-event` subscriber with `input` on stdin,
/// exporting only `lock_env` as `AIGIT_LOCKS`. Returns `Ok(None)` on exit 0,
/// or `Ok(Some(why))` on failure.
/// Why it did not take the events (`None` when it did), and its standard error.
pub(super) fn run_on_event(
    center: &Center,
    name: &str,
    lock_env: Option<&str>,
    scratch: &Path,
    input: &str,
    limit: Duration,
) -> Result<(Option<String>, String)> {
    let program = resolve_one(center, events::POINT, events::KEY, name);
    let mut cmd = match program.command_with_locks(
        events::POINT,
        Called::OnEvent,
        &Places::of(center),
        lock_env,
    ) {
        Ok(cmd) => cmd,
        Err(why) => return Ok((Some(why.message), String::new())),
    };
    cmd.current_dir(&center.git.common);
    center.done();
    let ran = run(cmd, scratch, input, limit, &|| Ok(false))?;
    let said = match &ran {
        Ran::Exited { stderr, .. } => tail(stderr.trim(), 2000),
        _ => String::new(),
    };
    Ok((ran.failure(limit, 2000), said))
}

/// How an external program run ended.
pub(crate) enum Ran {
    Exited {
        status: ExitStatus,
        stdout: String,
        stderr: String,
    },
    NoStart(String),
    Timeout,
    Flood,
    Stopped,
}

/// Run `cmd` with `input` on stdin, bounded output (`OUTPUT_MAX`), timeout `limit`,
/// and periodic cancellation poll `stop`.
pub(crate) fn run(
    cmd: Command,
    scratch: &Path,
    input: &str,
    limit: Duration,
    stop: &dyn Fn() -> Result<bool>,
) -> Result<Ran> {
    let files = ScratchFiles::for_base(scratch);
    let mut cmd = cmd;
    fs::write(&files.inp, input)?;
    cmd.stdin(File::open(&files.inp)?)
        .stdout(File::create(&files.out)?)
        .stderr(File::create(&files.errf)?);
    platform::own_group(&mut cmd);
    let spawned = cmd.spawn();
    drop(cmd);
    let mut child = match spawned {
        Ok(c) => c,
        Err(err) => return Ok(Ran::NoStart(err.to_string())),
    };
    let too_much = || {
        let size = |p: &PathBuf| fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        size(&files.out) + size(&files.errf) > OUTPUT_MAX
    };
    let deadline = Instant::now() + limit;
    let mut nap = FIRST_LOOK;
    let mut asked = Instant::now();
    let status = loop {
        let early = match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => Ok(Ran::Timeout),
            Ok(None) if too_much() => Ok(Ran::Flood),
            Ok(None) => {
                let due = asked.elapsed() >= STOP_EVERY;
                if due {
                    asked = Instant::now();
                }
                match due.then(stop) {
                    Some(Ok(true)) => Ok(Ran::Stopped),
                    Some(Err(e)) => Err(e),
                    _ => {
                        std::thread::sleep(nap);
                        nap = (nap * 2).min(STEP);
                        continue;
                    }
                }
            }
            Err(e) => Err(e.into()),
        };
        platform::kill_tree(&mut child);
        return early;
    };
    if too_much() {
        return Ok(Ran::Flood);
    }
    let read_lossy =
        |p: &Path| fs::read(p).map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    let stdout = read_lossy(&files.out)?;
    let stderr = read_lossy(&files.errf)?;
    Ok(Ran::Exited {
        status,
        stdout,
        stderr,
    })
}

impl Ran {
    pub(crate) fn failure(&self, limit: Duration, max: usize) -> Option<String> {
        match self {
            Ran::Exited { status, .. } if status.success() => None,
            Ran::Exited {
                status,
                stdout,
                stderr,
            } => {
                let said = format!("{}\n{}", stderr.trim(), stdout.trim());
                let said = tail(said.trim(), max);
                Some(if said.is_empty() {
                    format!("没有成功（{status}）")
                } else {
                    said
                })
            }
            Ran::NoStart(err) => Some(format!("无法启动：{err}")),
            Ran::Timeout => Some(format!("超过 {} 秒没有结束，已终止", limit.as_secs())),
            Ran::Flood => Some(format!("输出超过 {} MB，已终止", OUTPUT_MAX >> 20)),
            Ran::Stopped => Some("被停下了".to_string()),
        }
    }
}

/// The end of what a program said, for a message: at most `max` characters.
pub(crate) fn tail(text: &str, max: usize) -> String {
    let all: Vec<char> = text.chars().collect();
    all[all.len().saturating_sub(max)..].iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_is_named_by_one_plain_word() {
        for good in ["tests", "a", "review-2", "x_y.z", "9lives"] {
            assert!(plain(good), "{good}");
        }
        for bad in ["", "-x", ".x", "a b", "a/b", "..", "a\\b", "名字", "a\nb"] {
            assert!(!plain(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_tail_is_the_end() {
        assert_eq!(tail("abcdef", 3), "def");
        assert_eq!(tail("ab", 3), "ab");
        assert_eq!(tail("一二三四", 2), "三四");
    }

    #[test]
    fn env_cleanup_lists_match_documented_single_source() {
        let doc = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/plugins/environment.md");
        let text = std::fs::read_to_string(&doc)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", doc.display()));
        let extract = |prefix: &str| -> Vec<String> {
            let line = text
                .lines()
                .find(|l| l.starts_with(prefix))
                .unwrap_or_else(|| {
                    panic!("missing line starting with {prefix:?} in {}", doc.display())
                });
            let after = line.split_once('：').expect("colon").1;
            let list_part = after.split('。').next().unwrap_or(after);
            list_part
                .split('`')
                .skip(1)
                .step_by(2)
                .map(str::to_string)
                .collect()
        };
        let doc_git = extract("- **指路的 git 变量");
        let code_git: Vec<String> = git::LOCATION_VARS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(
            code_git, doc_git,
            "LOCATION_VARS drifted from environment.md"
        );

        let doc_hook = extract("- **外部程序与隔离上下文变量");
        let code_hook = vec![
            "AIGIT_DIR".to_string(),
            IN_HOOK.to_string(),
            git::NESTED.to_string(),
            IN_PLUGIN_STATUS.to_string(),
            platform::ENV.to_string(),
        ];
        assert_eq!(
            code_hook, doc_hook,
            "hook env vars drifted from environment.md"
        );
    }

    #[test]
    fn resolve_exe_from_preserves_matching_alias_and_falls_back_on_mismatch() {
        let base = std::env::temp_dir().join(format!(
            "aigit-exec-invoked-{}-{}",
            std::process::id(),
            platform::now()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let v1 = base.join("install-v1").join("bin");
        let cur = base.join("current").join("bin");
        std::fs::create_dir_all(&v1).unwrap();
        std::fs::create_dir_all(&cur).unwrap();
        let real = v1.join("aigit");
        let alias = cur.join("aigit");
        let other = cur.join("other");
        std::fs::write(&real, "v1").unwrap();
        std::fs::hard_link(&real, &alias).unwrap();
        std::fs::write(&other, "other").unwrap();

        assert_eq!(resolve_exe_from(Some(&alias), &real), alias);
        assert_eq!(resolve_exe_from(Some(&other), &real), real);
        assert_eq!(resolve_exe_from(Some(&cur.join("missing")), &real), real);
        assert_eq!(resolve_exe_from(None, &real), real);
        let _ = std::fs::remove_dir_all(&base);
    }
}
