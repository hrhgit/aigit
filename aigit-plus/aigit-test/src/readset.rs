//! Runtime read sets: a block's command runs under `aigit-readfs run`, which
//! mounts the test directory as it is and records which files were touched.
//! Only through its command and JSON (`docs/plus/readfs.md`). What a block
//! read is kept in `state.db` and only grows: one run may read less (a
//! build cache hit, a test that stopped early), so less read deletes nothing.

use crate::state::StateDb;
use crate::{Result, platform};
use rusqlite::params;
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};

const READFS: &str = "aigit-readfs";

/// `aigit-readfs` errors that mean the command never ran (it could not
/// mount): the command is run again without it.
const NOT_RUN: &[&str] = &["unsupported", "mount", "busy"];

/// `aigit-readfs` found and able to mount on this machine.
#[derive(Debug, Clone)]
pub struct ReadFs {
    exe: OsString,
}

impl ReadFs {
    /// `aigit-readfs check` on `PATH`: `None` when it is not installed or
    /// cannot mount here (no FUSE, another system).
    pub fn probe() -> Option<Self> {
        let exe = OsString::from(READFS);
        let out = Command::new(&exe)
            .arg("check")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let said: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        (out.status.success() && said["ok"] == true).then_some(Self { exe })
    }

    /// `script` run under `aigit-readfs run --dir <dir> --out <out>`.
    pub fn wrap(&self, script: &str, dir: &Path, out: &Path) -> Command {
        let mut cmd = Command::new(&self.exe);
        cmd.arg("run")
            .arg("--dir")
            .arg(dir)
            .arg("--out")
            .arg(out)
            .arg("--")
            .arg(platform::shell())
            .args(["-c", script]);
        cmd
    }
}

/// What one run touched, as `aigit-readfs` wrote it to `--out`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Touched {
    /// Opened, or only looked at (`read` and `stat`): with a build cache
    /// hit, sources are only in `stat`.
    pub seen: BTreeSet<String>,
    /// Looked for and not there (a file that appears later changes it too).
    pub missing: BTreeSet<String>,
}

/// What became of a run under `aigit-readfs`.
#[derive(Debug)]
pub enum Recorded {
    Touched(Touched),
    /// It could not mount, so the command did not run (`error`).
    NotRun(String),
    /// It ran, but no record came of it (`error` or why the JSON is bad).
    Lost(String),
}

/// Read what `aigit-readfs` wrote to `out`.
pub fn read_out(out: &Path) -> Recorded {
    let text = match std::fs::read_to_string(out) {
        Ok(text) => text,
        Err(e) => return Recorded::Lost(format!("读不到 {}：{e}", out.display())),
    };
    let said: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return Recorded::Lost(format!("{} 不是 JSON：{e}", out.display())),
    };
    if said["ok"] != true {
        let error = said["error"].as_str().unwrap_or("").to_string();
        if NOT_RUN.contains(&error.as_str()) {
            return Recorded::NotRun(error);
        }
        return Recorded::Lost(error);
    }
    let group = |name: &str| -> BTreeSet<String> {
        said[name]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    };
    let mut seen = group("read");
    seen.extend(group("stat"));
    Recorded::Touched(Touched {
        seen,
        missing: group("missing"),
    })
}

/// Only what belongs to the repository: files of the tree that were seen,
/// and missing paths in a directory of the tree (not in a build output or
/// in `.git`).
pub fn in_tree(touched: &Touched, tree: &[String]) -> Touched {
    let files: HashSet<&str> = tree.iter().map(String::as_str).collect();
    let mut dirs: HashSet<&str> = HashSet::from([""]);
    for path in tree {
        let mut p = path.as_str();
        while let Some((dir, _)) = p.rsplit_once('/') {
            if !dirs.insert(dir) {
                break;
            }
            p = dir;
        }
    }
    let parent = |p: &str| p.rsplit_once('/').map_or("", |(dir, _)| dir).to_string();
    Touched {
        seen: touched
            .seen
            .iter()
            .filter(|p| files.contains(p.as_str()))
            .cloned()
            .collect(),
        missing: touched
            .missing
            .iter()
            .filter(|p| !files.contains(p.as_str()) && dirs.contains(parent(p).as_str()))
            .cloned()
            .collect(),
    }
}

impl StateDb {
    /// Add what `block_key` touched to its read set (nothing is taken out).
    pub fn add_reads(&self, block_key: &str, touched: &Touched) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        add_reads_tx(&tx, block_key, touched, false)?;
        tx.commit()?;
        Ok(())
    }

    /// Replace `block_key`'s stored read set with `touched` (used by `--fresh`
    /// passing runs so dependencies removed during refactors stop triggering
    /// stale `uncovered` alarms).
    pub fn replace_reads(&self, block_key: &str, touched: &Touched) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        replace_reads_tx(&tx, block_key, touched)?;
        tx.commit()?;
        Ok(())
    }

    /// Clear `block_key`'s stored read set (used by `--fresh` passing runs when
    /// `readSet` is disabled or `aigit-readfs` is not installed).
    pub fn clear_reads(&self, block_key: &str) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        clear_reads_tx(&tx, block_key)?;
        tx.commit()?;
        Ok(())
    }

    /// The read set of `block_key`: files seen, and paths looked for and missing.
    pub fn reads(&self, block_key: &str) -> Result<Touched> {
        let mut stmt = self
            .conn()
            .prepare("SELECT path, missing FROM read_sets WHERE block_key=?1")?;
        let rows = stmt.query_map([block_key], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0))
        })?;
        let mut out = Touched::default();
        for row in rows {
            let (path, missing) = row?;
            if missing {
                out.missing.insert(path);
            } else {
                out.seen.insert(path);
            }
        }
        Ok(out)
    }
}

pub(crate) fn add_reads_tx(
    tx: &rusqlite::Transaction<'_>,
    block_key: &str,
    touched: &Touched,
    mark_recorded: bool,
) -> Result<()> {
    let mut put = tx.prepare(
        "INSERT INTO read_sets(block_key, path, missing, first_seen) VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(block_key, path) DO UPDATE SET missing = min(missing, excluded.missing)",
    )?;
    let now = crate::now();
    for p in &touched.seen {
        put.execute(params![block_key, p, 0, now])?;
    }
    for p in &touched.missing {
        put.execute(params![block_key, p, 1, now])?;
    }
    drop(put);
    if mark_recorded {
        tx.execute(
            "UPDATE block_state SET read_set_at=?1 WHERE block_key=?2",
            params![now, block_key],
        )?;
    }
    Ok(())
}

pub(crate) fn replace_reads_tx(
    tx: &rusqlite::Transaction<'_>,
    block_key: &str,
    touched: &Touched,
) -> Result<()> {
    clear_reads_tx(tx, block_key)?;
    add_reads_tx(tx, block_key, touched, true)
}

pub(crate) fn clear_reads_tx(tx: &rusqlite::Transaction<'_>, block_key: &str) -> Result<()> {
    tx.execute("DELETE FROM read_sets WHERE block_key=?1", [block_key])?;
    tx.execute(
        "UPDATE block_state SET read_set_at=NULL WHERE block_key=?1",
        [block_key],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn keeps_only_what_belongs_to_the_tree() {
        let touched = Touched {
            seen: set(&["src/a.rs", "target/debug/x", ".git/HEAD", "Cargo.lock"]),
            missing: set(&["src/b.rs", "target/debug/y", "src/a.rs", "z.txt"]),
        };
        let tree = ["src/a.rs".to_string(), "Cargo.lock".to_string()];
        let kept = in_tree(&touched, &tree);
        assert_eq!(kept.seen, set(&["Cargo.lock", "src/a.rs"]));
        assert_eq!(kept.missing, set(&["src/b.rs", "z.txt"]));
    }

    #[test]
    fn reads_the_out_file() {
        let dir = std::env::temp_dir().join(format!("aigit-test-readset-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("out.json");
        let ok = r#"{"ok":true,"exit_code":0,"read":["a"],"stat":["b"],"missing":["c"],"written":["d"],"listed":["."]}"#;
        std::fs::write(&out, ok).unwrap();
        let Recorded::Touched(t) = read_out(&out) else {
            panic!("touched")
        };
        assert_eq!((t.seen, t.missing), (set(&["a", "b"]), set(&["c"])));
        std::fs::write(
            &out,
            r#"{"ok":false,"error":"mount","message":"x","data":null}"#,
        )
        .unwrap();
        assert!(matches!(read_out(&out), Recorded::NotRun(e) if e == "mount"));
        std::fs::write(&out, r#"{"ok":false,"error":"unmount"}"#).unwrap();
        assert!(matches!(read_out(&out), Recorded::Lost(e) if e == "unmount"));
        std::fs::remove_file(&out).unwrap();
        assert!(matches!(read_out(&out), Recorded::Lost(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
