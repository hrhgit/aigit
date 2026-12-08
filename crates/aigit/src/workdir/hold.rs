//! Holds on a work directory: "someone is at work here, do not bring main
//! in", for a while.
//!
//! aigit brings main into a directory only when nobody is at work in it
//! (`WorkDir::open_if_free`): no command of ours runs there or waits there
//! for its landing. Others are at work in a directory too: a command an
//! agent left running in the background, a build, a test run. They say so
//! with a hold (`aigit hold --key <k> --for <秒>`), which lasts until it is
//! let go (`--release`) or runs out, so one that died does not keep main
//! out for good. Nothing has to stay up meanwhile.
//!
//! A hold is a file `aigit-hold/<key>` in the directory's git directory,
//! saying until when (Unix seconds). Several keys may hold at once; each
//! holder lets go of its own. It is written with the directory's lock held,
//! so once `hold` returns, no command that brings main in is under way.
use super::{LOCK, WorkDir, lock_file};
use aigit_core::error::{Result, err};
use aigit_core::hook;
use aigit_core::store::{Store, now};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const DIR: &str = "aigit-hold";
/// How long a hold lasts when the holder does not say.
pub const DEFAULT_SECS: u64 = 600;

/// What `aigit hold` asks for.
pub struct Ask<'a> {
    pub key: &'a str,
    /// Hold for so long; `None`: only look.
    pub secs: Option<u64>,
    pub release: bool,
}

fn holds_dir(gitdir: &Path) -> PathBuf {
    gitdir.join(DIR)
}

/// The holds on the directory whose git directory is `gitdir` that have
/// not run out, with until when. Those that have are removed.
pub(crate) fn current(gitdir: &Path) -> Vec<(String, i64)> {
    let Ok(list) = fs::read_dir(holds_dir(gitdir)) else {
        return vec![];
    };
    let now = now();
    let mut found = vec![];
    for entry in list.flatten() {
        let key = entry.file_name().to_string_lossy().into_owned();
        let until = fs::read_to_string(entry.path())
            .ok()
            .and_then(|text| text.trim().parse::<i64>().ok());
        match until {
            Some(until) if until > now => found.push((key, until)),
            // Run out, or not a hold: let go.
            _ if !key.starts_with('.') => {
                let _ = fs::remove_file(entry.path());
            }
            _ => {}
        }
    }
    found.sort();
    found
}

/// Whether someone holds the directory whose git directory is `gitdir`.
pub(crate) fn held(gitdir: &Path) -> bool {
    !current(gitdir).is_empty()
}

/// `aigit hold`: hold the directory around `start` for `ask.secs` under
/// `ask.key`, or let go of that hold, or only say what holds it.
pub fn hold(store: &Store, start: &Path, ask: &Ask) -> Result<Value> {
    if !hook::plain(ask.key) {
        let shown = ask.key.escape_debug();
        return err(
            "usage",
            format!("--key {shown} 不能用：只能是字母、数字和 - _ .，以字母或数字开头"),
        );
    }
    let (root, gitdir) = WorkDir::find(store, start)?;
    let file = holds_dir(&gitdir).join(ask.key);
    if ask.release || ask.secs.is_some() {
        // Taken: whoever brings main in has finished before this returns.
        let _lock = lock_file(&gitdir.join(LOCK))?;
        if ask.release {
            match fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        } else if let Some(secs) = ask.secs {
            fs::create_dir_all(holds_dir(&gitdir))?;
            let until = now().saturating_add(i64::try_from(secs).unwrap_or(i64::MAX));
            // Written whole, then put in place: a reader never sees half.
            let part = holds_dir(&gitdir).join(format!(".{}.{}", ask.key, std::process::id()));
            fs::write(&part, until.to_string())?;
            fs::rename(&part, &file)?;
        }
    }
    let holds: Vec<Value> = current(&gitdir)
        .into_iter()
        .map(|(key, until)| json!({"key": key, "until": until, "left": until - now()}))
        .collect();
    Ok(json!({
        "dir": root.to_string_lossy(),
        "held": !holds.is_empty(),
        "holds": holds,
    }))
}

pub fn text(r: &Value) -> String {
    let holds = r["holds"].as_array().cloned().unwrap_or_default();
    if holds.is_empty() {
        return "没有人占着这个目录：主干的新内容会照常自动并进来".to_string();
    }
    let said: Vec<String> = holds
        .iter()
        .map(|h| {
            format!(
                "{}（还有 {} 秒）",
                h["key"].as_str().unwrap_or(""),
                h["left"]
            )
        })
        .collect();
    format!(
        "这个目录被占着，主干的新内容先不自动并进来：{}",
        said.join("、")
    )
}
