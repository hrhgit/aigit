//! Shared throw-away repository and comparison helpers for `aigit-core` git tests.
#![allow(dead_code)]
use aigit_core::Git;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

pub struct Repo {
    pub root: PathBuf,
}

impl Repo {
    pub fn new(name: &str) -> Repo {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("aigit-git-test-{}-{n}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("repo")).unwrap();
        let config = "[user]\n\tname = tester\n\temail = tester@example.invalid\n[init]\n\tdefaultBranch = main\n";
        fs::write(root.join("gitconfig"), config).unwrap();
        let repo = Repo { root };
        repo.git(&["init", "-q", "-b", "main"]);
        repo
    }

    pub fn dir(&self) -> PathBuf {
        self.root.join("repo")
    }

    /// Another git process, as any other program on the machine would start one.
    pub fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(self.dir())
            .env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join(".config"))
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    /// What a git started in `dir` prints, or `None` when it fails there.
    pub fn git_at(&self, dir: &Path, args: &[&str]) -> Option<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join(".config"))
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        let printed = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
        out.status.success().then_some(printed)
    }

    pub fn commit(&self, text: &str) -> String {
        fs::write(self.dir().join("f.txt"), format!("{text}\n")).unwrap();
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", text]);
        self.git(&["rev-parse", "HEAD"])
    }

    pub fn open(&self, how: How) -> Git {
        let git = Git::new(self.dir().join(".git"));
        match how {
            How::Program => git.only_git(),
            How::Library => git,
        }
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

pub const MAIN: &str = "refs/heads/main";

/// Who answers: the git program, one started per question, or the library
/// inside this process.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum How {
    Program,
    Library,
}

pub const BOTH: [How; 2] = [How::Program, How::Library];

/// The whole suite is also run with the library switched off for every
/// aigit (`AIGIT_NO_LIB`). There is no library to test then.
pub fn library_is_off() -> bool {
    std::env::var_os("AIGIT_NO_LIB").is_some()
}

/// The questions so far went where the test means them to go.
pub fn answering(git: &Git, how: How) -> bool {
    match how {
        How::Program => !git.has_library() && git.started() > 0,
        How::Library => git.has_library(),
    }
}

/// What a question was answered with, in a form that can be compared.
pub fn said<T: std::fmt::Debug>(answer: aigit_core::Result<T>) -> String {
    match answer {
        Ok(answer) => format!("{answer:?}"),
        Err(e) => format!("error {}", e.code),
    }
}

pub fn logged(answer: aigit_core::Result<Vec<aigit_core::git::Logged>>) -> String {
    said(answer.map(|commits| {
        let each = |c: aigit_core::git::Logged| (c.id, c.parent, c.author, c.message);
        commits.into_iter().map(each).collect::<Vec<_>>()
    }))
}

pub fn text(path: &Path) -> String {
    path.to_str().unwrap().to_string()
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
