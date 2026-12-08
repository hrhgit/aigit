//! Resolving which work directory a hook call belongs to, and warning when a
//! tool writes outside the session's `cwd` into the repository's `aigit.main`
//! checkout.

use super::hook::Call;
use super::place::{self, Place};
use super::state::DirState;
use super::word::{CORE, Word};
use super::words;
use crate::contract::{HookEvent, Reply, Tool};
use std::path::PathBuf;

/// The most paths of one call looked at to find its work directory: a
/// search may name many, and all of them are mostly in one directory.
const MAX_LOCATED: usize = 8;

/// Word key for a one-shot warning queued on hosts that cannot reply on `AfterTool`.
const MAIN_CHECKOUT_WARN_KEY: &str = "main-checkout-write";

/// The work directory a call is about: the one holding the files it names
/// (a subagent may write in another directory by absolute path); the
/// session's directory for calls that name none (shell commands), or
/// whose files are in no directory of a repository using aigit, or when a
/// write target falls outside `cwd` into the repository's `aigit.main` checkout.
pub fn where_called(event: &HookEvent, cwd: Option<PathBuf>) -> Option<Place> {
    let named = event.tool.iter().flat_map(|t| {
        let writes = t.writes.iter().flatten();
        writes.chain(&t.reads).chain(&t.looks)
    });
    let mut tried = Vec::new();
    for path in named.take(MAX_LOCATED) {
        let abs = match (&cwd, path.is_absolute()) {
            (_, true) => path.clone(),
            (Some(cwd), false) => cwd.join(path),
            (None, false) => continue,
        };
        let Some(dir) = abs.ancestors().find(|d| d.is_dir()) else {
            continue;
        };
        if tried.iter().any(|t: &PathBuf| t == dir) {
            continue;
        }
        tried.push(dir.to_path_buf());
        if let Some(mut place) = Place::locate(dir) {
            // Do not hijack a session's worktree onto the main checkout when an
            // agent writes outside its own `cwd` into `aigit.main`: stay on the
            // session's directory so `after_tool` can warn without polluting
            // main checkout state.
            if let Some(cwd_dir) = &cwd
                && !place::is_within(cwd_dir, &place.root)
                && place
                    .main_checkout()
                    .is_some_and(|(main_root, _)| place::is_within(&place.root, &main_root))
            {
                continue;
            }
            // Relative paths stay relative to where the session is.
            place.cwd = cwd.clone().unwrap_or_else(|| dir.to_path_buf());
            return Some(place);
        }
    }
    cwd.and_then(|cwd| Place::locate(&cwd))
}

/// When a tool wrote to target(s) outside `event.cwd` that land inside the
/// repository's `aigit.main` checkout, return a warning message. Zero extra
/// git commands when all write targets stay inside `event.cwd`.
pub fn main_checkout_warning(call: &Call, tool: &Tool) -> Option<String> {
    let cwd = call.event.cwd.as_deref()?;
    let writes = tool.writes.as_deref()?;
    let outside: Vec<PathBuf> = writes
        .iter()
        .map(|p| call.place.absolute(p))
        .filter(|abs| !place::is_within(abs, cwd))
        .collect();
    if outside.is_empty() {
        return None;
    }
    let (main_root, branch) = call.place.main_checkout()?;
    if place::is_within(cwd, &main_root) {
        return None;
    }
    let mut hit: Vec<String> = outside
        .iter()
        .filter_map(|abs| place::relative_to(&main_root, abs))
        .collect();
    if hit.is_empty() {
        return None;
    }
    hit.sort();
    hit.dedup();
    Some(words::wrote_main_checkout(
        &main_root.to_string_lossy(),
        &branch,
        &hit,
    ))
}

/// Attach a main-checkout write warning directly to `reply` when the host can
/// carry `Context` after a tool, otherwise queue it as a one-shot due note for
/// the next `BeforeModel` / `TurnStart` (e.g. agy).
pub fn attach_main_checkout_warning(
    call: &Call,
    state: &mut DirState,
    agent: &str,
    reply: Reply,
    warn: String,
) -> Reply {
    let formatted = format!("（aigit 附注）{warn}");
    let can_carry = call.host.can_reply(
        call.event,
        &Reply::Context {
            text: String::new(),
        },
    );
    if can_carry {
        return match reply {
            Reply::Nothing => Reply::Context { text: formatted },
            Reply::Context { mut text } => {
                text.push('\n');
                text.push_str(&formatted);
                Reply::Context { text }
            }
            other => other,
        };
    }
    let mut word = Word::new(
        CORE,
        MAIN_CHECKOUT_WARN_KEY,
        false,
        vec![MAIN_CHECKOUT_WARN_KEY.into()],
        warn,
    );
    word.owner = Some(agent.to_string());
    word.due.push(MAIN_CHECKOUT_WARN_KEY.into());
    state.put(word, false);
    reply
}
