//! Programs from outside that are asked or told something at a point: the
//! file in `hooks/` for that point, and the plugins named for it in the
//! configuration. One way to find them and one way to run them, whatever
//! the point is.
use crate::error::Result;
use crate::git::Git;
use crate::platform;
use crate::store::Store;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

/// More output than this from a program, and it is stopped.
pub(crate) const OUTPUT_MAX: u64 = 4 << 20;
/// While a program runs it is looked at this often, once it has run for a
/// while. The first looks come sooner (`FIRST_LOOK`, then twice as long each
/// time): the queue asks one program after another for every landing, and
/// one that answers in a millisecond must not cost a whole step.
const STEP: Duration = Duration::from_millis(20);
const FIRST_LOOK: Duration = Duration::from_millis(1);
/// How often it is asked whether the answer is still wanted.
const STOP_EVERY: Duration = Duration::from_millis(200);

/// Structured category of an infrastructure or protocol failure running a
/// hook/plugin (as opposed to a normal hook decision such as test failure).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InfraKind {
    /// Hook file or plugin binary could not be found.
    NotFound,
    /// Invalid plugin name or unreadable plugin configuration.
    BadConfig,
    /// OS failed to start the hook process.
    Spawn,
    /// Hook exceeded its time limit and was terminated.
    Timeout,
    /// Hook exceeded `OUTPUT_MAX` and was terminated.
    Flood,
    /// Hook returned an invalid JSON `decision`/`paths` or non-zero exit with `allow`/`pending`.
    BadAnswer,
    /// Hook explicitly reported an infrastructure failure (`{"decision":"deny","infra":true}`).
    Infra,
}

impl InfraKind {
    pub fn as_str(self) -> &'static str {
        match self {
            InfraKind::NotFound => "not_found",
            InfraKind::BadConfig => "bad_config",
            InfraKind::Spawn => "spawn",
            InfraKind::Timeout => "timeout",
            InfraKind::Flood => "flood",
            InfraKind::BadAnswer => "bad_answer",
            InfraKind::Infra => "infra",
        }
    }
}

/// Why a hook or plugin program could not be located or prepared.
#[derive(Clone, Debug)]
pub struct Missing {
    pub kind: InfraKind,
    pub message: String,
}

/// One program to run at a point.
pub struct Program {
    /// "" for the file in `hooks/`; else the plugin's name, for `aigit-<name>`.
    pub name: String,
    /// Where it is, or why it cannot be run.
    pub path: std::result::Result<PathBuf, Missing>,
}

/// A plugin's name is one plain word: it becomes part of the name of a
/// program, of a file and of a key in the database.
pub fn plain(name: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(part)
}

/// Single invalid-name message shared by hooks, plugins, and holds.
pub(crate) fn bad_name_message(label: &str, name: &str) -> String {
    let shown = name.escape_debug();
    format!("{label} {shown} 不能用：只能是字母、数字和 - _ .，以字母或数字开头")
}

/// Validate a plain identifier (`plain(name)`), returning a `usage` error on failure.
pub fn check_plain(label: &str, name: &str) -> Result<()> {
    if plain(name) {
        return Ok(());
    }
    crate::error::err("usage", bad_name_message(label, name))
}

/// Who there is for `point`, by name: "" for the file `hooks/<point>` if
/// there is one, then every name under `key` in the configuration, in the
/// order written there. A name written twice counts once.
pub fn names(store: &Store, point: &str, key: &str) -> Result<Vec<String>> {
    let mut found = vec![];
    if platform::find_hook(&store.dir.join("hooks"), point).is_some() {
        found.push(String::new());
    }
    for name in store.git.config_all(key)? {
        if !found.contains(&name) {
            found.push(name);
        }
    }
    Ok(found)
}

/// The configuration key under which plugin `name`'s program is written
/// down when it is registered (`aigit plugin add`): `aigit.<name>.program`.
pub fn program_key(name: &str) -> String {
    format!("aigit.{name}.program")
}

/// The multi-valued configuration key listing which event kinds plugin `name`
/// subscribes to (`aigit.<name>.events`). Absent means all event kinds.
pub fn events_key(name: &str) -> String {
    format!("aigit.{name}.events")
}

/// Where plugin `name`'s program `aigit-<name>` is: the one written down
/// for it when it was registered (`program_key`), else the first one on
/// PATH. So every command finds the same program for a registered plugin,
/// whatever PATH the one that runs it has: the queue runner, the program
/// that hands events over and `aigit status` alike (like git's
/// `core.hooksPath`, the repository says where, not the caller). One
/// written down that is gone is said so, not looked for elsewhere.
pub fn locate(git: &Git, name: &str) -> std::result::Result<PathBuf, Missing> {
    let program = format!("aigit-{name}");
    let key = program_key(name);
    match git.config(&key) {
        Ok(Some(path)) => {
            let path = PathBuf::from(path);
            if path.is_file() {
                Ok(path)
            } else {
                Err(Missing {
                    kind: InfraKind::NotFound,
                    message: format!(
                        "登记时记下的程序 {} 不在了（配置 {key}）：重新运行 aigit plugin add {name}，或者去掉这个配置",
                        path.display()
                    ),
                })
            }
        }
        Ok(None) => platform::find_program(&program).ok_or_else(|| Missing {
            kind: InfraKind::NotFound,
            message: format!("没有找到程序 {program}"),
        }),
        Err(e) => Err(Missing {
            kind: InfraKind::BadConfig,
            message: format!("读不出配置 {key}：{}", e.message),
        }),
    }
}

/// The programs for `point` (see `names`), each with where it is.
pub fn programs(store: &Store, point: &str, key: &str) -> Result<Vec<Program>> {
    let locate = |name: String| {
        let path = if name.is_empty() {
            platform::find_hook(&store.dir.join("hooks"), point).ok_or_else(|| Missing {
                kind: InfraKind::NotFound,
                message: format!("hooks/{point} 不见了"),
            })
        } else if !plain(&name) {
            Err(Missing {
                kind: InfraKind::BadConfig,
                message: bad_name_message(&format!("配置 {key} 里的名字"), &name),
            })
        } else {
            locate(&store.git, &name).map_err(|mut why| {
                why.message = format!("{}（配置 {key} 里登记了 {name}）", why.message);
                why
            })
        };
        Program { name, path }
    };
    Ok(names(store, point, key)?.into_iter().map(locate).collect())
}

/// How a program `name` (`""` for the hook file, else plugin name) is shown at `point`.
pub(crate) fn shown_name(name: &str, point: &str) -> String {
    if name.is_empty() {
        format!("hooks/{point}")
    } else {
        format!("aigit-{name}")
    }
}

impl Program {
    /// What to call it in messages.
    pub fn shown(&self, point: &str) -> String {
        shown_name(&self.name, point)
    }

    /// The command that runs it at `point`, called as `called` says (its
    /// environment, `Called::prepare`) for the repository `at`. The file in
    /// `hooks/` is run as it is; a plugin is told the point as its first
    /// argument.
    pub fn command(
        &self,
        point: &str,
        called: Called,
        at: &Places,
    ) -> std::result::Result<Command, Missing> {
        let path = self.path.as_ref().map_err(Missing::clone)?;
        let mut cmd = platform::hook_command(path);
        if !self.name.is_empty() {
            cmd.arg(point);
        }
        called.prepare(&mut cmd, at);
        Ok(cmd)
    }
}

/// Set for a program asked how it stands for `aigit status`, and so for
/// whatever it starts: an `aigit status` it runs does not ask the plugins
/// again (which would ask it again).
pub const IN_PLUGIN_STATUS: &str = "AIGIT_IN_PLUGIN_STATUS";

/// Where a repository's things are, for a program run for it: its data
/// directory and git's common directory. Plain paths, so threads share it.
#[derive(Clone, Debug)]
pub struct Places {
    pub data_dir: PathBuf,
    pub common: PathBuf,
}

impl Places {
    pub fn of(store: &Store) -> Places {
        Places {
            data_dir: store.dir.clone(),
            common: store.git.common.clone(),
        }
    }
}

/// How a program from outside is called: one environment per way, set in
/// one place (`docs/plugins/environment.md`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Called {
    /// Asked before a landing (holds `queue.lock`) or cancel (`stage: "cancel"`,
    /// releases `aigit-work.lock`); `GIT_DIR` is the repository, `AIGIT_HOOK` says so.
    PreLand,
    /// Told of events (holds `event.lock`).
    OnEvent,
    /// Asked how it stands, for `aigit status` (holds no locks).
    Status,
    /// Asked to bring main into a work directory's files
    /// (`aigit.followCommand`): holds `aigit-work.lock` (plus `spread.lock` via `spread`).
    Follow,
}

/// The environment of a plugin run as `aigit [-C <dir>] <name> …`: the
/// caller's, with `AIGIT_EXE` and without `AIGIT_DIR` (one left from whoever
/// ran this aigit would name another repository than the one the plugin
/// finds from where it runs). When `-C <dir>` was given (`switched_dir`),
/// git location variables are cleared too so the plugin targets `<dir>`
/// instead of a caller's `GIT_DIR`.
pub fn as_command(cmd: &mut Command, switched_dir: bool) {
    if let Ok(exe) = std::env::current_exe() {
        cmd.env("AIGIT_EXE", exe);
    }
    cmd.env_remove("AIGIT_DIR");
    if switched_dir {
        for key in crate::git::LOCATION_VARS {
            cmd.env_remove(key);
        }
    }
}

impl Called {
    /// Set `cmd`'s environment for this way of calling. Every way gets
    /// `AIGIT_EXE`, the aigit that started it.
    pub fn prepare(self, cmd: &mut Command, at: &Places) {
        if let Ok(exe) = std::env::current_exe() {
            cmd.env("AIGIT_EXE", exe);
        }
        for key in crate::git::LOCATION_VARS {
            cmd.env_remove(key);
        }
        cmd.env("AIGIT_DIR", &at.data_dir)
            .env_remove(crate::queue::IN_HOOK)
            .env_remove(crate::git::NESTED)
            .env_remove(IN_PLUGIN_STATUS)
            .env_remove(crate::locks::ENV);
        if let Some(locks) = crate::locks::export_env() {
            cmd.env(crate::locks::ENV, locks);
        }
        match self {
            Called::PreLand => {
                cmd.env("GIT_DIR", &at.common)
                    .env(crate::queue::IN_HOOK, crate::queue::POINT);
            }
            Called::Status => {
                cmd.env(IN_PLUGIN_STATUS, "1");
            }
            Called::OnEvent | Called::Follow => {}
        }
    }
}

/// Where a run keeps what goes in and comes out: a file named `name` (and
/// endings) in the data directory's `tmp/`.
pub fn scratch(data_dir: &Path, name: &str) -> Result<PathBuf> {
    let dir = data_dir.join("tmp");
    fs::create_dir_all(&dir)?;
    Ok(dir.join(name))
}

/// Remove what a run that was killed left in `tmp/`: the files whose name
/// starts with `prefix`, those not touched for `older` at least. Called by
/// whoever holds the lock that only such runs take, so none of them is
/// still at work.
pub fn sweep(data_dir: &Path, prefix: &str, older: Duration) {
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

/// How a run ended.
pub enum Ran {
    Exited {
        status: ExitStatus,
        stdout: String,
        stderr: String,
    },
    /// It could not be started.
    NoStart(String),
    Timeout,
    /// It wrote more than `OUTPUT_MAX`.
    Flood,
    /// `stop` said the answer is no longer wanted.
    Stopped,
}

/// Run `cmd` with `input` on its standard input and wait for it, `limit` at
/// most. What it writes goes to files named after `scratch` (removed again)
/// and is bounded. `stop` is asked now and then whether the answer is still
/// wanted. Whatever ends the wait early ends the program and what it started.
pub fn run(
    mut cmd: Command,
    scratch: &Path,
    input: &str,
    limit: Duration,
    stop: &dyn Fn() -> Result<bool>,
) -> Result<Ran> {
    let file = |ending: &str| {
        let mut name = scratch.as_os_str().to_owned();
        name.push(ending);
        PathBuf::from(name)
    };
    let (inp, out, errf) = (file(".in"), file(".out"), file(".err"));
    let cleanup = || {
        for p in [&inp, &out, &errf] {
            let _ = fs::remove_file(p);
        }
    };
    fs::write(&inp, input)?;
    cmd.stdin(File::open(&inp)?)
        .stdout(File::create(&out)?)
        .stderr(File::create(&errf)?);
    platform::own_group(&mut cmd);
    let spawned = cmd.spawn();
    drop(cmd); // it holds the three files open
    let mut child = match spawned {
        Ok(c) => c,
        Err(err) => {
            cleanup();
            return Ok(Ran::NoStart(err.to_string()));
        }
    };
    let too_much = || {
        let size = |p: &PathBuf| fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        size(&out) + size(&errf) > OUTPUT_MAX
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
        cleanup();
        return early;
    };
    if too_much() {
        cleanup();
        return Ok(Ran::Flood);
    }
    let read_lossy =
        |p: &Path| fs::read(p).map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    let stdout = read_lossy(&out);
    let stderr = read_lossy(&errf);
    cleanup();
    Ok(Ran::Exited {
        status,
        stdout: stdout?,
        stderr: stderr?,
    })
}

impl Ran {
    /// Why a run that ended otherwise than with success did not do: `None`
    /// for success. `limit` is the time it had; `max` how much of what it
    /// said to keep.
    pub fn failure(&self, limit: Duration, max: usize) -> Option<String> {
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
pub fn tail(text: &str, max: usize) -> String {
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
        let code_git: Vec<String> = crate::git::LOCATION_VARS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(
            code_git, doc_git,
            "LOCATION_VARS drifted from environment.md"
        );

        let doc_hook = extract("- **hook 与隔离上下文变量");
        let code_hook = vec![
            "AIGIT_DIR".to_string(),
            crate::queue::IN_HOOK.to_string(),
            crate::git::NESTED.to_string(),
            IN_PLUGIN_STATUS.to_string(),
            crate::locks::ENV.to_string(),
        ];
        assert_eq!(
            code_hook, doc_hook,
            "hook env vars drifted from environment.md"
        );
    }
}
