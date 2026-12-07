//! Commands for people and other plugins: `aigit agent tell`, `install`,
//! `uninstall`. Their JSON output keeps its fields; new ones may be added.

use super::place::Place;
use super::run::{git, now};
use super::state::{self, Note};
use serde_json::{Value, json};
use std::path::Path;

/// A failure, as aigit reports one.
pub fn failure(code: &str, message: impl Into<String>) -> Value {
    json!({"ok": false, "error": code, "message": message.into(), "data": null})
}

/// The value of `--name <value>` (or `--name=<value>`).
fn option(args: &[String], name: &str) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == name {
            return iter.next().cloned();
        }
        if let Some(value) = arg.strip_prefix(&format!("{name}=")) {
            return Some(value.to_string());
        }
    }
    None
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

/// `tell --dir <dir> --key <key> [--interrupt] --text <text>` and
/// `tell --dir <dir> --key <key> --clear`.
///
/// Saying again under the same key replaces what waits; the same words
/// again are not handed over twice. `--clear` takes back what has not been
/// handed over (and forgets what has, so the same words would be said
/// again).
pub fn tell(args: &[String]) -> Value {
    let (Some(dir), Some(key)) = (option(args, "--dir"), option(args, "--key")) else {
        return failure(
            "usage",
            "用法：aigit agent tell --dir <工作目录> --key <键> [--interrupt] --text <话> | --clear",
        );
    };
    let clear = flag(args, "--clear");
    let text = option(args, "--text");
    if clear == text.is_some() {
        return failure("usage", "要么给 --text，要么给 --clear");
    }
    if key.is_empty() || text.as_deref().is_some_and(|t| t.trim().is_empty()) {
        return failure("usage", "--key 和 --text 不能是空的");
    }
    let Some(place) = Place::locate(Path::new(&dir)) else {
        return failure(
            "not_aigit",
            format!("{dir} 不是用着 aigit 的仓库里的工作目录"),
        );
    };
    let root = place.root.to_string_lossy().into_owned();
    let mut locked = match state::lock(&place.data(), &root) {
        Ok(locked) => locked,
        Err(e) => return failure("state", e),
    };
    let interrupt = flag(args, "--interrupt");
    // Once the session has ended, a note is not kept for anyone to read.
    let dropped = (locked.state.session_ended.is_some() && !interrupt).then(now);
    let notes = &mut locked.state.notes;
    let (waiting, cleared) = match text {
        None => (false, notes.remove(&key).is_some()),
        Some(text) => {
            let same = notes
                .get(&key)
                .is_some_and(|n| n.text == text && n.interrupt == interrupt);
            if !same {
                notes.insert(
                    key.clone(),
                    Note {
                        text,
                        interrupt,
                        since: now(),
                        delivered: dropped,
                    },
                );
            }
            (notes[&key].delivered.is_none(), false)
        }
    };
    // Told as done: on the disk first.
    if let Err(e) = locked.save(true) {
        return failure("state", e);
    }
    json!({"ok": true, "dir": root, "key": key, "interrupt": interrupt,
           "waiting": waiting, "cleared": cleared})
}

/// The plugin's name in `aigit.onEvent`.
const NAME: &str = "agent";

/// `install`: be told of events in this repository (`aigit.onEvent`).
/// `uninstall`: stop. Hooks in the hosts are installed with each host's
/// own plugin commands, not here.
pub fn install(dir: &Path, on: bool) -> Value {
    if git(dir, &["rev-parse", "--git-dir"]).is_err() {
        return failure("not_a_repo", "这里不是 git 仓库");
    }
    let listed = git(dir, &["config", "--get-all", "aigit.onEvent"])
        .unwrap_or_default()
        .lines()
        .any(|l| l.trim() == NAME);
    let changed = match (on, listed) {
        (true, false) => git(dir, &["config", "--add", "aigit.onEvent", NAME]).map(|_| true),
        (false, true) => git(
            dir,
            &[
                "config",
                "--unset-all",
                "aigit.onEvent",
                &format!("^{NAME}$"),
            ],
        )
        .map(|_| true),
        _ => Ok(false),
    };
    match changed {
        Ok(changed) => json!({"ok": true, "installed": on, "changed": changed}),
        Err(e) => failure("config", e),
    }
}
