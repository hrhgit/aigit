//! A throw-away repository and helpers to drive the real `aigit` program on it.
#![allow(dead_code, unused_imports)]
pub mod event_storage;
mod follow;
mod native_storage;
mod wait;
pub use aigit_test_kit::test_path;
pub use native_storage::{
    NativeKeyPart, native_batch_put_json, native_clear_durable_events, native_db,
    native_delete_change, native_delete_key, native_delete_rows, native_delete_tag,
    native_delete_versions, native_durable_events, native_event_max, native_event_seq_for_entry,
    native_json, native_json_rows, native_key, native_key_texts, native_put_json,
    native_update_rows,
};
pub use wait::{ReleaseGate, WAIT_LIMIT, next_second, wait_child_output, wait_locks_free};

use serde_json::Value;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

pub fn aigit_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit")
}
pub const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
/// Main: a ref of the center's own, not a branch.
pub const MAIN: &str = "refs/aigit/main";
/// Static center locks the queue, branch mirror and conflict refresh may hold.
/// Dynamic per-subscriber locks under `event-locks/*.event.lock` are also checked by
/// `wait::wait_locks_free` whenever `event-locks/` exists.
pub const CENTER_LOCKS: &[&str] = &["runner.lock", "queue.lock", "branch.lock", "refresh.lock"];
static NEXT: AtomicUsize = AtomicUsize::new(0);

pub struct Lab {
    pub root: PathBuf,
    /// Set on every command this lab runs.
    pub env: Vec<(String, String)>,
}

pub struct Run {
    pub code: i32,
    pub json: Value,
    pub out: String,
    pub err: String,
}

impl Lab {
    /// A scratch directory with its own git configuration, and nothing else.
    pub fn empty(name: &str) -> Lab {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("aigit-test-{}-{n}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        // No hook in a test may run for long, whatever the code under test does.
        let config = "[user]\n\tname = tester\n\temail = tester@example.invalid\n[init]\n\tdefaultBranch = main\n[aigit]\n\thookTimeout = 120\n";
        fs::write(root.join("gitconfig"), config).unwrap();
        Lab { root, env: vec![] }
    }

    /// A repository with two files on the branch `main`, checked out in its
    /// own directory, and an aigit center whose main starts there.
    pub fn new(name: &str) -> Lab {
        let lab = Lab::empty(name);
        let repo = lab.repo();
        fs::create_dir_all(&repo).unwrap();
        lab.git(&repo, &["init", "-q", "-b", "main"]);
        lab.write(&repo, "f.txt", LINES);
        lab.write(&repo, "g.txt", "g\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "init"]);
        lab.quiet(&repo, &["init"]);
        lab.quiet(&repo, &["queue", "run"]);
        lab
    }

    pub fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    pub fn data(&self) -> PathBuf {
        self.repo().join(".git").join("aigit")
    }

    pub fn command(&self, program: &str, dir: &Path) -> Command {
        let mut c = Command::new(program);
        // The plugins of this lab (`plugin`) are found, and nobody else's.
        c.env("PATH", test_path([self.root.join("bin")]));
        for k in [
            "AIGIT_AGENT",
            "AIGIT_FAILPOINT",
            "AIGIT_HOOK",
            "AIGIT_LOCKS",
            "AIGIT_NESTED",
            "AIGIT_NO_RUNNER",
            "AIGIT_TEST_EDIT",
            "AIGIT_TEST_GIT_VERSION",
            "AIGIT_TEST_HELD",
            "AIGIT_TEST_ERRORPOINT",
            "AIGIT_TEST_PAUSE",
            // Keep the lab's ordinary index and identity independent of the
            // process launching the tests. Individual cases can override below.
            "TZ",
            "GIT_COMMITTER_NAME",
            "GIT_COMMITTER_EMAIL",
            "GIT_COMMITTER_DATE",
            "GIT_ATTR_SOURCE",
            "GIT_INDEX_VERSION",
            "GIT_DIR",
            "GIT_INDEX_FILE",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_PREFIX",
            "GIT_CONFIG",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_LOCAL",
            "GIT_CONFIG_COUNT",
            "GIT_QUARANTINE_PATH",
            "GIT_NAMESPACE",
            "GIT_SHALLOW_FILE",
            "GIT_GRAFT_FILE",
            "GIT_REPLACE_REF_BASE",
            "GIT_SUPER_PREFIX",
        ] {
            c.env_remove(k);
        }
        for (name, _) in std::env::vars_os() {
            let Some(name_text) = name.to_str() else {
                continue;
            };
            if name_text.starts_with("GIT_CONFIG_KEY_")
                || name_text.starts_with("GIT_CONFIG_VALUE_")
            {
                c.env_remove(name);
            }
        }
        c.current_dir(dir)
            .env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join(".config"))
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let (code, out) = self.git_code(dir, args);
        assert_eq!(code, 0, "git {args:?} failed: {out}");
        out
    }

    pub fn git_code(&self, dir: &Path, args: &[&str]) -> (i32, String) {
        let out = self.command("git", dir).args(args).output().unwrap();
        let text = if out.status.success() {
            &out.stdout
        } else {
            &out.stderr
        };
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(text).trim_end().to_string(),
        )
    }

    /// Run git in `dir` the way a person does: everything it says, on
    /// either output. It must succeed.
    pub fn git_said(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.command("git", dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    }

    fn spawn_aigit(
        &self,
        dir: &Path,
        args: &[&str],
        envs: &[(&str, &str)],
        stdin: Option<&str>,
    ) -> std::process::Child {
        let mut c = self.command(aigit_bin(), dir);
        c.arg("--json")
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        for (k, v) in envs {
            c.env(k, v);
        }
        let mut child = c.spawn().unwrap();
        if let Some(text) = stdin
            && let Err(e) = child.stdin.take().unwrap().write_all(text.as_bytes())
            && e.kind() != std::io::ErrorKind::BrokenPipe
        {
            panic!("failed writing stdin: {e}");
        }
        child
    }

    fn run_from_output(out: std::process::Output) -> Run {
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        Run {
            code: out.status.code().unwrap_or(-1),
            json: serde_json::from_str(stdout.trim()).unwrap_or(Value::Null),
            out: stdout,
            err: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// Run `aigit --json <args>` in `dir`.
    pub fn run(
        &self,
        dir: &Path,
        args: &[&str],
        envs: &[(&str, &str)],
        stdin: Option<&str>,
    ) -> Run {
        let child = self.spawn_aigit(dir, args, envs, stdin);
        Self::run_from_output(child.wait_with_output().unwrap())
    }

    /// Run `aigit --json <args>` in `dir` with a deadline, killing the child on timeout.
    pub fn run_timeout(
        &self,
        dir: &Path,
        args: &[&str],
        envs: &[(&str, &str)],
        stdin: Option<&str>,
        limit: Duration,
    ) -> Run {
        let child = self.spawn_aigit(dir, args, envs, stdin);
        let what = format!("aigit {} in {}", args.join(" "), dir.display());
        Self::run_from_output(wait::wait_child_output(&what, child, limit))
    }

    /// Run `aigit <args>` in `dir` the way a person does: everything it says.
    pub fn text(&self, dir: &Path, args: &[&str]) -> String {
        let mut c = self.command(aigit_bin(), dir);
        let out = c.args(args).stdin(Stdio::null()).output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        said + &String::from_utf8_lossy(&out.stderr)
    }

    /// Run a command that must succeed; returns its JSON.
    pub fn ok(&self, dir: &Path, args: &[&str]) -> Value {
        let r = self.run(dir, args, &[], None);
        assert_eq!(r.code, 0, "aigit {args:?} failed: {} {}", r.out, r.err);
        r.json
    }

    /// The same, without starting a queue runner: the test drives the queue itself.
    pub fn quiet(&self, dir: &Path, args: &[&str]) -> Value {
        let r = self.run(dir, args, &[("AIGIT_NO_RUNNER", "1")], None);
        assert_eq!(r.code, 0, "aigit {args:?} failed: {} {}", r.out, r.err);
        r.json
    }

    pub fn request(&self, mut req: Value) -> Run {
        if let Some(map) = req.as_object_mut() {
            map.entry("protocol").or_insert_with(|| Value::from(2));
        }
        self.raw_request(req)
    }

    pub fn raw_request(&self, req: Value) -> Run {
        self.run(
            &self.repo(),
            &["request"],
            &[("AIGIT_NO_RUNNER", "1")],
            Some(&req.to_string()),
        )
    }

    /// No directory moves by itself (tests/mirror_*.rs, tests/spread.rs): for
    /// tests of what `sync` does when it is the one to bring main in.
    pub fn no_follow(&self) {
        self.git(&self.repo(), &["config", "aigit.follow", "false"]);
    }

    pub fn connect(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        self.quiet(&self.repo(), &["connect", path.to_str().unwrap()]);
        path
    }

    pub fn write(&self, dir: &Path, file: &str, content: &str) {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    pub fn read(&self, dir: &Path, file: &str) -> String {
        fs::read_to_string(dir.join(file)).unwrap_or_default()
    }

    /// Replace line `n` (counting from 1) of a file.
    pub fn set_line(&self, dir: &Path, file: &str, n: usize, text: &str) {
        let old = self.read(dir, file);
        let mut lines: Vec<&str> = old.lines().collect();
        lines[n - 1] = text;
        self.write(dir, file, &(lines.join("\n") + "\n"));
    }

    pub fn line(&self, dir: &Path, file: &str, n: usize) -> String {
        self.read(dir, file)
            .lines()
            .nth(n - 1)
            .unwrap_or("")
            .to_string()
    }

    pub fn main(&self) -> String {
        self.git(&self.repo(), &["rev-parse", MAIN])
    }

    /// Where the repository's own branch `main` is. It and main are kept
    /// level (tests/mirror_*.rs).
    pub fn branch_main(&self) -> String {
        self.git(&self.repo(), &["rev-parse", "refs/heads/main"])
    }

    /// A file as it is on main.
    pub fn on_main(&self, file: &str) -> String {
        self.git(&self.repo(), &["show", &format!("{MAIN}:{file}")])
    }

    pub fn main_line(&self, file: &str, n: usize) -> String {
        self.on_main(file)
            .lines()
            .nth(n - 1)
            .unwrap_or("")
            .to_string()
    }

    pub fn commits_on_main(&self) -> usize {
        self.git(&self.repo(), &["rev-list", "--count", MAIN])
            .parse()
            .unwrap()
    }

    /// The id of the change a work directory is working on (read-only; never starts a runner).
    pub fn change(&self, dir: &Path) -> String {
        self.quiet(dir, &["status"])["status"]["change"]["id"]
            .as_str()
            .unwrap_or("")
            .to_string()
    }

    /// Install the pre-land hook: a shell script.
    pub fn hook(&self, script: &str) {
        self.hook_at("pre-land", script);
    }

    /// Install the file in `hooks/` for a point: a shell script.
    pub fn hook_at(&self, point: &str, script: &str) {
        self.script(&self.data().join("hooks").join(point), script);
    }

    /// Put a plugin where this lab's commands find it: the program
    /// `aigit-<name>`, a shell script.
    pub fn plugin(&self, name: &str, script: &str) {
        let path = self.root.join("bin").join(format!("aigit-{name}"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        self.script(&path, script);
    }

    /// Name a plugin for a point: `key` is `aigit.preLand` or `aigit.onEvent`.
    pub fn name_plugin(&self, key: &str, name: &str) {
        self.git(&self.repo(), &["config", "--add", key, name]);
    }

    fn script(&self, path: &Path, script: &str) {
        fs::write(path, format!("#!/bin/sh\n{script}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    pub fn events(&self) -> Vec<Value> {
        self.quiet(&self.repo(), &["events", "--limit", "100000"])["events"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    pub fn count(&self, kind: &str, change: Option<&str>) -> usize {
        let of = |e: &&Value| e["kind"] == kind && change.is_none_or(|c| e["change"] == c);
        self.events().iter().filter(of).count()
    }

    pub fn entries(&self) -> Vec<Value> {
        self.quiet(&self.repo(), &["queue", "ls", "--all"])["entries"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    pub fn entry(&self, id: i64) -> Value {
        self.entries()
            .into_iter()
            .find(|e| e["entry"] == id)
            .unwrap_or(Value::Null)
    }

    pub fn wait_until(&self, what: &str, done: impl FnMut() -> bool) {
        wait::wait_until(what, done);
    }

    pub fn wait_until_ok<T, E: fmt::Display>(
        &self,
        what: &str,
        check: impl FnMut() -> Result<T, E>,
    ) -> T {
        wait::wait_until_ok(what, check)
    }

    /// Drive an explicit queue pass and drain active writers, including
    /// worktree writers that have already dropped the check dispatch lock.
    pub fn settle(&self) {
        self.settle_at(&self.repo(), &self.data());
    }

    /// Wait until background runners/plugins on an arbitrary center directory
    /// (`dir` inside the repo, `data_dir` = `<common>/aigit`) have drained and
    /// released their center and worktree locks.
    pub fn settle_at(&self, dir: &Path, data_dir: &Path) {
        self.wait_until_ok("the queue to drain", || {
            let r = self.quiet(dir, &["queue", "run"]);
            if r["running"] == false {
                Ok(())
            } else {
                Err(r)
            }
        });
        self.wait_idle_at(data_dir);
    }

    /// Wait for active center, subscriber and worktree writers without starting `queue run`.
    pub fn wait_idle(&self) {
        self.wait_idle_at(&self.data());
    }

    /// As `wait_idle`, for an arbitrary center.
    pub fn wait_idle_at(&self, data_dir: &Path) {
        if let Err(held) = wait::drain_locks(data_dir, CENTER_LOCKS, WAIT_LIMIT, true) {
            panic!(
                "timed out after {WAIT_LIMIT:?} waiting for background runner locks to clear; still held: {held:?}"
            );
        }
    }

    /// `git status --short` of a directory.
    pub fn status(&self, dir: &Path) -> String {
        self.git(dir, &["status", "--short"])
    }

    /// The branch a directory is on, or "" when HEAD is detached.
    pub fn branch(&self, dir: &Path) -> String {
        let (code, out) = self.git_code(dir, &["symbolic-ref", "--quiet", "HEAD"]);
        if code == 0 { out } else { String::new() }
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        if std::env::var_os("AIGIT_TEST_KEEP").is_some() || std::thread::panicking() {
            return;
        }
        // Give queue, worktree and event writers a chance to finish. An idle
        // center cannot prove a directory has caught up. Tests that depend
        // on that must wait for the directory's own state before teardown.
        let _ = wait::drain_locks(&self.data(), CENTER_LOCKS, Duration::from_secs(30), true);
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

pub fn landed(v: &Value) -> bool {
    v["entry"]["state"] == "landed"
}

pub fn parents(lab: &Lab, commit: &str) -> Vec<String> {
    let said = lab.git(&lab.repo(), &["log", "-1", "--format=%P", commit]);
    said.split(' ').map(str::to_string).collect()
}

/// How the two stand, as any command run in `dir` reports it (never starts a runner).
pub fn mirror(lab: &Lab, dir: &Path) -> Value {
    lab.quiet(dir, &["status"])["mirror"].clone()
}

pub fn moves_of_main(lab: &Lab) -> Vec<Value> {
    let moved = |e: &Value| e["kind"] == "main_advanced";
    lab.events().into_iter().filter(moved).collect()
}

/// One change, published and queued, with no runner started.
pub fn queued(lab: &Lab, name: &str, line: usize, text: &str) -> (PathBuf, String, Value) {
    let w = lab.root.join(name);
    let connected = lab.run(
        &lab.repo(),
        &["connect", w.to_str().unwrap()],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(connected.code, 0, "{} {}", connected.out, connected.err);
    lab.set_line(&w, "f.txt", line, text);
    let entry = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    let change = entry["change"].as_str().unwrap().to_string();
    (w, change, entry)
}

/// Whether expensive / long-running tests are enabled (`AIGIT_TEST_LONG=1`,
/// modeled on git's `GIT_TEST_LONG`).
pub fn expensive() -> bool {
    std::env::var("AIGIT_TEST_LONG").is_ok_and(|v| {
        let v = v.trim().to_ascii_lowercase();
        !v.is_empty() && v != "0" && v != "false" && v != "no"
    })
}

/// Proptest configuration scaled by test tier: uses `default_cases` normally,
/// `long_cases` when `AIGIT_TEST_LONG=1`, and honors explicit `PROPTEST_CASES`.
pub fn proptest_config(default_cases: u32, long_cases: u32) -> proptest::test_runner::Config {
    let mut c = proptest::test_runner::Config {
        failure_persistence: None,
        ..proptest::test_runner::Config::default()
    };
    if std::env::var_os("PROPTEST_CASES").is_none() {
        c.cases = if expensive() {
            long_cases
        } else {
            default_cases
        };
    }
    c
}

/// Write an executable script file (sets mode 0o755 on Unix).
pub fn write_exec(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A version made by someone other than the author: `edit` changes the files of `on`.
pub fn helper_version(
    lab: &Lab,
    change: &str,
    on: &str,
    base: &str,
    file: &str,
    content: &str,
) -> String {
    let repo = lab.repo();
    let index = lab.root.join("helper-index");
    let git = |args: &[&str], stdin: Option<&str>| -> String {
        let mut c = lab.command("git", &repo);
        c.args(args).env("GIT_INDEX_FILE", &index);
        c.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = c.spawn().unwrap();
        if let Err(e) = child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.unwrap_or("").as_bytes())
            && e.kind() != std::io::ErrorKind::BrokenPipe
        {
            panic!("failed writing git stdin: {e}");
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["read-tree", on], None);
    let blob = git(&["hash-object", "-w", "--stdin"], Some(content));
    git(
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{blob},{file}"),
        ],
        None,
    );
    let tree = git(&["write-tree"], None);
    git(
        &["commit-tree", &tree, "-p", base],
        Some(&format!("helper\n\nAigit-Change: {change}\n")),
    )
}
