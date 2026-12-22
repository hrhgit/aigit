//! Shared throw-away repository and comparison helpers for `aigit-core` git tests.
#![allow(dead_code)]
use aigit_core::Git;
use aigit_core::store::Store;
use aigit_store::{Database, Durability};
use serde_json::Value;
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
        let out = self.git_command(&self.dir()).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    /// What a git started in `dir` prints, or `None` when it fails there.
    pub fn git_at(&self, dir: &Path, args: &[&str]) -> Option<String> {
        let out = self
            .git_command(&self.root)
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        let printed = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
        out.status.success().then_some(printed)
    }

    fn git_command(&self, dir: &Path) -> Command {
        let mut command = Command::new("git");
        for (name, _) in std::env::vars_os() {
            let Some(name_text) = name.to_str() else {
                continue;
            };
            if matches!(
                name_text,
                "GIT_CONFIG"
                    | "GIT_CONFIG_PARAMETERS"
                    | "GIT_CONFIG_SYSTEM"
                    | "GIT_CONFIG_GLOBAL"
                    | "GIT_CONFIG_LOCAL"
                    | "GIT_CONFIG_COUNT"
            ) || name_text.starts_with("GIT_CONFIG_KEY_")
                || name_text.starts_with("GIT_CONFIG_VALUE_")
            {
                command.env_remove(name);
            }
        }
        command
            .current_dir(dir)
            .env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join(".config"))
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        command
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

// Match the kernel's private index tags when probing or removing stored facts.
const META: u8 = 1;
const LANDING: u8 = 10;
const LANDING_BY_CHANGE: u8 = 11;
const LANDING_BY_STEP: u8 = 12;
const REVERTED_AT: u8 = 13;
const LANDING_BY_VERSION: u8 = 35;

fn text_key(tag: u8, value: &str) -> Vec<u8> {
    let mut key = vec![tag];
    key.extend_from_slice(&(value.len() as u64).to_be_bytes());
    key.extend_from_slice(value.as_bytes());
    key
}

fn database(store: &Store) -> Database {
    Database::open(&store.dir.join("state.db"), false).unwrap()
}

/// Read a scalar metadata value without running reconciliation.
pub fn meta_value(store: &Store, key: &str) -> Option<String> {
    database(store)
        .get(&text_key(META, key))
        .unwrap()
        .map(|value| serde_json::from_slice(&value).unwrap())
}

/// Set or remove a metadata value for a recovery test.
pub fn set_meta(store: &Store, key: &str, value: Option<&str>) {
    database(store)
        .write(Durability::Buffered, |db| -> std::io::Result<()> {
            let key = text_key(META, key);
            if let Some(value) = value {
                db.put(key, serde_json::to_vec(value).unwrap());
            } else {
                db.delete(key);
            }
            Ok(())
        })
        .unwrap();
}

/// Remove landing facts and their indexes while retaining trunk positions.
pub fn clear_trunk_landings(store: &Store) {
    database(store)
        .write(Durability::Buffered, |db| -> std::io::Result<()> {
            for tag in [
                LANDING,
                LANDING_BY_CHANGE,
                LANDING_BY_STEP,
                REVERTED_AT,
                LANDING_BY_VERSION,
            ] {
                for (key, _) in db.scan(&[tag]..&[tag + 1], false, usize::MAX)? {
                    db.delete(key);
                }
            }
            Ok(())
        })
        .unwrap();
}

/// Minimum recorded trunk step, used by the non-negative-step invariant.
pub fn min_trunk_step(store: &Store) -> i64 {
    database(store)
        .scan(&[LANDING]..&[LANDING + 1], false, usize::MAX)
        .unwrap()
        .into_iter()
        .map(|(_, value)| {
            let fact: Value = serde_json::from_slice(&value).unwrap();
            fact["row"]["step_no"].as_i64().unwrap()
        })
        .min()
        .unwrap_or(0)
}

/// Count a landing fact by its exact main commit.
pub fn trunk_landing_count(store: &Store, commit: &str) -> i64 {
    i64::from(
        database(store)
            .get(&text_key(LANDING, commit))
            .unwrap()
            .is_some(),
    )
}

/// Trunk landing facts in step and batch order, from one snapshot.
pub fn trunk_snapshot(store: &Store) -> Vec<(String, String, String, Option<String>)> {
    database(store)
        .read(|db| -> std::io::Result<_> {
            let rows = db
                .scan(
                    &[LANDING_BY_STEP]..&[LANDING_BY_STEP + 1],
                    false,
                    usize::MAX,
                )?
                .into_iter()
                .map(|(_, value)| {
                    let commit: String = serde_json::from_slice(&value).unwrap();
                    let fact = db.get(&text_key(LANDING, &commit))?.unwrap();
                    let fact: Value = serde_json::from_slice(&fact).unwrap();
                    let row = &fact["row"];
                    Ok((
                        row["main_commit"].as_str().unwrap().to_owned(),
                        row["change_id"].as_str().unwrap().to_owned(),
                        row["version"].as_str().unwrap().to_owned(),
                        row["reverted_by"].as_str().map(str::to_owned),
                    ))
                })
                .collect::<std::io::Result<_>>()?;
            Ok(rows)
        })
        .unwrap()
}

/// The durable event watermark as recorded in the journal.
pub fn durable_events(store: &Store) -> i64 {
    database(store).watermarks().unwrap().1 as i64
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
