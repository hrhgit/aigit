//! Duty 4: before a landing, ask the file `hooks/pre-land` and every plugin
//! named in `aigit.preLand` (`docs/plugins/pre-land.md`).
use super::candidate::Version;
use super::runner::Entry;
use super::title;
use crate::error::Result;
use crate::hook;
use crate::names::Who;
use crate::store::{Store, one};
use serde_json::{Value, json};

/// Set for the pre-land hook, and so for whatever it starts. A command of
/// ours that waited there for the queue would wait for the runner, which
/// is waiting for the hook.
pub const IN_HOOK: &str = "AIGIT_HOOK";

/// The point before a landing, and where the plugins to ask at it are named.
pub const POINT: &str = "pre-land";

pub const KEY: &str = "aigit.preLand";

pub(super) enum Decision {
    Allow,
    Deny(String),
    Pending(String),
    Canceled,
}

/// Ask about one exact candidate, which turns the tree of main (`trees[0]`)
/// into `trees[1]`: the file `hooks/pre-land`, then every plugin named in
/// `aigit.preLand`, one after the other until one does not allow. Returns
/// what was decided, and the name of the plugin that decided it ("" for the
/// file in `hooks/`, and when all allowed).
///
/// Nobody to ask: allow. A program that is named and not there, cannot be
/// started, crashes or takes too long: deny.
#[allow(clippy::too_many_arguments)]
pub(super) fn ask_hook(
    store: &Store,
    e: &Entry,
    v: &Version,
    made_who: &Who,
    main: &str,
    candidate: &str,
    trees: [&str; 2],
    extra: &Value,
) -> Result<(Decision, String)> {
    let asked = hook::programs(store, POINT, KEY)?;
    if asked.is_empty() {
        return Ok((Decision::Allow, String::new()));
    }
    let [main_tree, tree] = trees;
    let paths = store.changed_paths(main_tree, tree)?;
    store.git.rest(); // a hook may run for a long time
    let mut input = json!({
        "stage": "land", "entry": e.id, "attempt": e.attempts + 1,
        "who": made_who.to_json(),
        "change": {
            "id": e.change, "title": title(&store.db, &e.change)?,
            "name": v.who.name, "who": v.who.to_json(), "labels": v.labels,
        },
        "version": e.version, "base": v.latest.base, "main": main,
        "candidate": candidate, "tree": tree, "paths": paths,
    });
    // What it takes back, for a request that does.
    for (k, val) in extra.as_object().into_iter().flatten() {
        input[k] = val.clone();
    }
    let input = input.to_string();
    for program in &asked {
        // What a plugin says is passed on under its name; the file in
        // `hooks/` speaks for itself, as it did when it was the only one.
        let named = |why: String| match (program.name.is_empty(), why.is_empty()) {
            (true, _) => why,
            (false, true) => program.shown(POINT),
            (false, false) => format!("{}：{why}", program.shown(POINT)),
        };
        let decision = match ask_one(store, e, program, &input)? {
            Decision::Allow => continue,
            Decision::Deny(why) => Decision::Deny(named(why)),
            Decision::Pending(why) => Decision::Pending(named(why)),
            Decision::Canceled => Decision::Canceled,
        };
        return Ok((decision, program.name.clone()));
    }
    Ok((Decision::Allow, String::new()))
}

/// Ask one program. `input` is what it reads.
fn ask_one(store: &Store, e: &Entry, program: &hook::Program, input: &str) -> Result<Decision> {
    let mut cmd = match program.command(POINT) {
        Ok(cmd) => cmd,
        Err(why) => return Ok(Decision::Deny(why)),
    };
    cmd.current_dir(&store.dir)
        .env("GIT_DIR", &store.git.common)
        .env("AIGIT_DIR", &store.dir)
        .env(IN_HOOK, POINT)
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    let limit = store.config_secs("aigit.hookTimeout", 3600);
    let scratch = store.dir.join(format!("hook-{}", e.id));
    // Canceled meanwhile: nobody wants the answer any more.
    let stop = || {
        let state: Option<String> = one(&store.db, "SELECT state FROM queue WHERE id=?1", [e.id])?;
        Ok(state.as_deref() != Some("asking"))
    };
    let deny = |why: String| Ok(Decision::Deny(why));
    let (status, stdout, stderr) = match hook::run(cmd, &scratch, input, limit, &stop)? {
        hook::Ran::Exited {
            status,
            stdout,
            stderr,
        } => (status, stdout, stderr),
        hook::Ran::NoStart(err) => return deny(format!("hook 无法启动：{err}")),
        hook::Ran::Timeout => return deny("hook 超时".to_string()),
        hook::Ran::Flood => {
            let max = hook::OUTPUT_MAX >> 20;
            return deny(format!("hook 的输出超过 {max} MB，已终止"));
        }
        hook::Ran::Stopped => return Ok(Decision::Canceled),
    };
    // An answer in JSON says what it decides. One that says something else
    // than the three answers is not taken for any of them: it is refused,
    // and so is "allow" or "pending" from a program that failed.
    if let Ok(reply @ Value::Object(_)) = serde_json::from_str::<Value>(stdout.trim())
        && let Some(decision) = reply.get("decision")
    {
        let why = reply["reason"].as_str().unwrap_or("").to_string();
        match decision.as_str() {
            Some("allow") if status.success() => return Ok(Decision::Allow),
            Some("pending") if status.success() => return Ok(Decision::Pending(why)),
            Some("deny") => return deny(why),
            Some("allow" | "pending") => {} // failed: refused below, with what it said
            _ => {
                let text = format!(
                    "hook 的回答里 decision 是 {decision}，只认 allow、deny、pending，按不放行"
                );
                return deny(text);
            }
        }
    }
    if status.success() {
        return Ok(Decision::Allow);
    }
    let mut why = format!("{}\n{}", stderr.trim(), stdout.trim())
        .trim()
        .to_string();
    if why.is_empty() {
        why = format!("hook 不放行（{status}）");
    }
    deny(hook::tail(&why, 4000))
}
