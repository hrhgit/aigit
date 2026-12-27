//! Starting the `git` program with a clean environment and reading its output.
use super::{Git, NESTED};
use crate::error::{Error, Result, err};
use crate::platform;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

/// Environment variables that redirect git to another repository or object store.
/// Canonical list is documented in `docs/plugins/environment.md` (shared with `aigit-plugin-kit`).
pub const LOCATION_VARS: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_PREFIX",
];

pub struct RawOut {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

pub struct Out {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    /// Whether what git printed was text (UTF-8). If not, `stdout` has a
    /// replacement character wherever it was not.
    pub text: bool,
}

/// File names travel as text here. One that text cannot carry (bytes that
/// are not UTF-8) is refused rather than half understood.
pub(super) fn names(out: &Out) -> Result<()> {
    if out.text {
        return Ok(());
    }
    unreadable_name()
}

pub(super) fn unreadable_name<T>() -> Result<T> {
    err(
        "path",
        "aigit 现在不支持不是 UTF-8 的文件名：有这样名字的文件被改了。把它改个名字再试",
    )
}

/// `PATH` for git: the caller's, with the directory of this program last, so
/// the merge driver installed beside it is found however short the `PATH` a
/// service was given. `None`: nothing to add.
fn path_with_companions() -> Option<&'static OsStr> {
    static PATH: OnceLock<Option<OsString>> = OnceLock::new();
    PATH.get_or_init(|| {
        let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
        // An empty `PATH` names no directory, not the current one.
        let path = std::env::var_os("PATH").filter(|p| !p.is_empty());
        let mut dirs: Vec<_> = path.iter().flat_map(std::env::split_paths).collect();
        if dirs.contains(&dir) {
            return None;
        }
        dirs.push(dir);
        std::env::join_paths(dirs).ok()
    })
    .as_deref()
}

impl Git {
    pub(crate) fn command(&self) -> Command {
        let mut c = Command::new(platform::git_program());
        // Do not let a surrounding git process (a hook, an alias) redirect us.
        for k in LOCATION_VARS {
            c.env_remove(k);
        }
        match (&self.work, &self.gitdir) {
            (Some(w), Some(gd)) => {
                // Pin gitdir + worktree via environment so `git` never escapes
                // into a parent repository if `<w>/.git` disappears, while keeping
                // argv clean (`git -C <w> <subcommand> ...`) for trace2 observers.
                c.arg("-C")
                    .arg(w)
                    .env("GIT_DIR", gd)
                    .env("GIT_WORK_TREE", w);
            }
            (Some(w), None) => {
                c.arg("-C").arg(w);
            }
            (None, Some(gd)) => {
                c.arg("--git-dir").arg(gd);
            }
            (None, None) => {
                c.arg("--git-dir").arg(&self.common);
            }
        }
        if let Some(path) = path_with_companions() {
            c.env("PATH", path);
        }
        c.env("GIT_TERMINAL_PROMPT", "0");
        // What is recorded is what the objects say. A replacement set up in
        // this repository (git replace) would make one object read as another.
        c.env("GIT_NO_REPLACE_OBJECTS", "1");
        c.env("GIT_NO_LAZY_FETCH", "1");
        c.env(NESTED, "1");
        c
    }

    pub fn exec(&self, args: &[&str], envs: &[(&str, &str)], stdin: Option<&str>) -> Result<Out> {
        self.exec_input(args, envs, stdin.map(str::as_bytes))
    }

    pub fn exec_input(
        &self,
        args: &[&str],
        envs: &[(&str, &str)],
        stdin: Option<&[u8]>,
    ) -> Result<Out> {
        Ok(text_out(self.exec_bytes(args, envs, stdin)?))
    }

    pub fn exec_bytes(
        &self,
        args: &[&str],
        envs: &[(&str, &str)],
        stdin: Option<&[u8]>,
    ) -> Result<RawOut> {
        let child = self.spawn(args, envs, stdin.is_some())?;
        finish(child, stdin)
    }

    pub(crate) fn exec_bytes_os(
        &self,
        args: &[&std::ffi::OsStr],
        envs: &[(&str, &str)],
        stdin: Option<&[u8]>,
    ) -> Result<RawOut> {
        let child = self.spawn(args, envs, stdin.is_some())?;
        finish(child, stdin)
    }

    /// Several gits at once, each with its arguments and standard input:
    /// started here, then fed and read side by side.
    pub(crate) fn exec_many(&self, runs: &[(Vec<&str>, Vec<u8>)]) -> Vec<Result<Out>> {
        let children: Vec<Result<std::process::Child>> = runs
            .iter()
            .map(|(args, _)| self.spawn(args, &[], true))
            .collect();
        let raw: Vec<Result<RawOut>> = std::thread::scope(|scope| {
            let running: Vec<_> = children
                .into_iter()
                .zip(runs)
                .map(|(child, (_, input))| {
                    scope.spawn(move || finish(child?, Some(input.as_slice())))
                })
                .collect();
            running
                .into_iter()
                .map(|job| {
                    job.join()
                        .unwrap_or_else(|_| err("git", "读 git 输出的线程出错"))
                })
                .collect()
        });
        raw.into_iter().map(|r| r.map(text_out)).collect()
    }

    fn spawn<S: AsRef<std::ffi::OsStr>>(
        &self,
        args: &[S],
        envs: &[(&str, &str)],
        piped: bool,
    ) -> Result<std::process::Child> {
        self.started.fetch_add(1, Ordering::SeqCst);
        let mut c = self.command();
        // Disable GPG signature verification output and force UTF-8 log output
        // globally so `git log` / `show` never inject `gpg:` lines or re-encode
        // commit messages into non-UTF-8 bytes (e.g. ISO-8859-1 / UTF-16, R-07).
        // Skip for `git config` so config queries still read the real value.
        let is_config = args
            .first()
            .is_some_and(|a| a.as_ref() == std::ffi::OsStr::new("config"));
        if !is_config {
            c.arg("-c")
                .arg("log.showSignature=false")
                .arg("-c")
                .arg("i18n.logOutputEncoding=utf-8");
        }
        c.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (k, v) in envs {
            c.env(k, v);
        }
        c.stdin(if piped { Stdio::piped() } else { Stdio::null() });
        c.spawn()
            .map_err(|e| Error::new("git", format!("无法运行 git：{e}")))
    }

    /// Run a git command that must succeed; returns its output without the final newline.
    pub fn run_env(
        &self,
        args: &[&str],
        envs: &[(&str, &str)],
        stdin: Option<&str>,
    ) -> Result<String> {
        let out = self.exec(args, envs, stdin)?;
        if out.code != 0 {
            return err(
                "git",
                format!("git {} 失败：{}", args.join(" "), out.stderr.trim()),
            );
        }
        Ok(out.stdout.trim_end_matches(['\n', '\r']).to_string())
    }

    pub fn run(&self, args: &[&str]) -> Result<String> {
        self.run_env(args, &[], None)
    }
}

fn text_out(raw: RawOut) -> Out {
    let (stdout, text) = match String::from_utf8(raw.stdout) {
        Ok(text) => (text, true),
        Err(odd) => (String::from_utf8_lossy(odd.as_bytes()).into_owned(), false),
    };
    Out {
        code: raw.code,
        stdout,
        stderr: raw.stderr,
        text,
    }
}

/// Feeds a started git `stdin` while reading all it prints, so neither
/// side waits on a full pipe, then waits for it to end.
fn finish(mut child: std::process::Child, stdin: Option<&[u8]>) -> Result<RawOut> {
    let (out, write_err) = std::thread::scope(|scope| {
        let writer = match stdin {
            Some(bytes) => {
                let mut pipe = child.stdin.take().expect("stdin was piped");
                match std::thread::Builder::new().spawn_scoped(scope, move || pipe.write_all(bytes))
                {
                    Ok(handle) => Some(handle),
                    Err(e) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return (Err(e), None);
                    }
                }
            }
            None => None,
        };
        let out = child.wait_with_output();
        let write_err = writer.and_then(|handle| match handle.join() {
            Ok(Err(e)) if e.kind() != std::io::ErrorKind::BrokenPipe => Some(e),
            _ => None,
        });
        (out, write_err)
    });
    let out = out?;
    if let Some(e) = write_err {
        return Err(e.into());
    }
    Ok(RawOut {
        code: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}
