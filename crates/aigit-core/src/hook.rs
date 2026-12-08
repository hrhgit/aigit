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
pub const OUTPUT_MAX: u64 = 4 << 20;
/// While a program runs it is looked at this often, once it has run for a
/// while. The first looks come sooner (`FIRST_LOOK`, then twice as long each
/// time): the queue asks one program after another for every landing, and
/// one that answers in a millisecond must not cost a whole step.
const STEP: Duration = Duration::from_millis(20);
const FIRST_LOOK: Duration = Duration::from_millis(1);
/// How often it is asked whether the answer is still wanted.
const STOP_EVERY: Duration = Duration::from_millis(200);

/// One program to run at a point.
pub struct Program {
    /// "" for the file in `hooks/`; else the plugin's name, for `aigit-<name>`.
    pub name: String,
    /// Where it is, or why it cannot be run.
    pub path: std::result::Result<PathBuf, String>,
}

/// A plugin's name is one plain word: it becomes part of the name of a
/// program, of a file and of a key in the database.
pub fn plain(name: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(part)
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

/// Where plugin `name`'s program `aigit-<name>` is: the one written down
/// for it when it was registered (`program_key`), else the first one on
/// PATH. So every command finds the same program for a registered plugin,
/// whatever PATH the one that runs it has: the queue runner, the program
/// that hands events over and `aigit status` alike (like git's
/// `core.hooksPath`, the repository says where, not the caller). One
/// written down that is gone is said so, not looked for elsewhere.
pub fn locate(git: &Git, name: &str) -> std::result::Result<PathBuf, String> {
    let program = format!("aigit-{name}");
    let key = program_key(name);
    match git.config(&key) {
        Ok(Some(path)) => {
            let path = PathBuf::from(path);
            if path.is_file() {
                Ok(path)
            } else {
                Err(format!(
                    "登记时记下的程序 {} 不在了（配置 {key}）：重新运行 aigit plugin add {name}，或者去掉这个配置",
                    path.display()
                ))
            }
        }
        Ok(None) => {
            platform::find_program(&program).ok_or_else(|| format!("没有找到程序 {program}"))
        }
        Err(e) => Err(format!("读不出配置 {key}：{}", e.message)),
    }
}

/// The programs for `point` (see `names`), each with where it is.
pub fn programs(store: &Store, point: &str, key: &str) -> Result<Vec<Program>> {
    let locate = |name: String| {
        let path = if name.is_empty() {
            platform::find_hook(&store.dir.join("hooks"), point)
                .ok_or_else(|| format!("hooks/{point} 不见了"))
        } else if !plain(&name) {
            let shown = name.escape_debug();
            Err(format!(
                "配置 {key} 里的名字 {shown} 不能用：只能是字母、数字和 - _ .，以字母或数字开头"
            ))
        } else {
            locate(&store.git, &name).map_err(|why| format!("{why}（配置 {key} 里登记了 {name}）"))
        };
        Program { name, path }
    };
    Ok(names(store, point, key)?.into_iter().map(locate).collect())
}

impl Program {
    /// What to call it in messages.
    pub fn shown(&self, point: &str) -> String {
        if self.name.is_empty() {
            format!("hooks/{point}")
        } else {
            format!("aigit-{}", self.name)
        }
    }

    /// The command that runs it at `point`. The file in `hooks/` is run as
    /// it is; a plugin is told the point as its first argument. Either can
    /// reach the aigit that started it as `$AIGIT_EXE`.
    pub fn command(&self, point: &str) -> std::result::Result<Command, String> {
        let path = self.path.as_ref().map_err(String::clone)?;
        let mut cmd = platform::hook_command(path);
        if !self.name.is_empty() {
            cmd.arg(point);
        }
        if let Ok(exe) = std::env::current_exe() {
            cmd.env("AIGIT_EXE", exe);
        }
        Ok(cmd)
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
}
