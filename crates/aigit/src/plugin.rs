//! Plugins that are told what happened.
//!
//! Not in the kernel: the kernel records events, and whoever wants them reads
//! them (`aigit events`). This is one such reader. Any command that leaves
//! events behind starts it, so a plugin needs no process of its own that
//! stays up: it hands the events not handed over yet to `hooks/on-event`
//! and to every plugin named in `aigit.onEvent`.
//!
//! (The programs asked before a landing are the kernel's: `queue/pre_land.rs`. Both
//! kinds are found and run the same way: `hook.rs`.)
use crate::plugin_status;
use crate::text::{lines_or, s};
use crate::workdir::{lock_at, try_take};
use aigit_core::error::{Error, Result, err};
use aigit_core::store::{now, test_pause};
use aigit_core::{Git, Store, events, hook, platform, queue};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const POINT: &str = "on-event";
pub const KEY: &str = "aigit.onEvent";
/// Up to which event a program has been told: `event_seen:<name>`.
const SEEN: &str = "event_seen";
/// The last failure of a program, until it is told again with success.
const FAILED: &str = "event_failed";
const LOCK: &str = "event.lock";
/// So many events at a time.
const BATCH: i64 = 1000;

/// The repository of this command, once it is known to have someone to tell.
static TELLING: OnceLock<PathBuf> = OnceLock::new();

fn seen(store: &Store, name: &str) -> Result<Option<i64>> {
    let text = store.meta(&format!("{SEEN}:{name}"))?;
    Ok(text.and_then(|text| text.parse().ok()))
}

fn failure(store: &Store, name: &str) -> Option<Value> {
    let text = store.meta(&format!("{FAILED}:{name}")).ok().flatten()?;
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object)
}

/// How long a program that failed `tries` times in a row is left alone:
/// `step` seconds, twice as long each time, an hour at most (or `step`, if
/// that is more).
fn wait(step: i64, tries: i64) -> i64 {
    step.saturating_mul(1 << (tries.clamp(1, 16) - 1))
        .min(step.max(3600))
}

/// When a program that failed is tried again.
fn retry_at(store: &Store, failed: &Value) -> i64 {
    let step = store.config_secs("aigit.eventRetry", 60).as_secs() as i64;
    let wait = wait(step, failed["tries"].as_i64().unwrap_or(1));
    failed["time"].as_i64().unwrap_or(0).saturating_add(wait)
}

/// When a command starts: whoever is named and has not been seen before is
/// told of what happens from here on, this command's own events included.
/// What happened before it was named is not sent after it.
pub fn notice(store: &Store) -> Result<()> {
    let names = hook::names(store, POINT, KEY)?;
    if names.is_empty() {
        return Ok(());
    }
    let _ = TELLING.set(store.git.common.clone());
    for name in names {
        if seen(store, &name)?.is_none() {
            // The newest event as it is in the write that notes it: one
            // written in between is not left out of what is sent.
            store.init_meta_to_last_event(&format!("{SEEN}:{name}"))?;
        }
    }
    Ok(())
}

/// Is anyone owed events, and is it time to hand them over? `skip`: names
/// not to count.
fn pending(store: &Store, skip: &BTreeSet<String>) -> Result<bool> {
    let names = hook::names(store, POINT, KEY)?;
    if names.is_empty() {
        return Ok(false);
    }
    let last = events::last_event(store)?;
    for name in names {
        let behind = seen(store, &name)?.is_some_and(|seen| seen < last);
        let waits = || failure(store, &name).is_some_and(|failed| now() < retry_at(store, &failed));
        if behind && !skip.contains(&name) && !waits() {
            return Ok(true);
        }
    }
    Ok(false)
}

enum Told {
    /// So many events, and it has them all now.
    All(usize),
    /// So many events, and then it failed.
    Failed(usize),
    /// It failed not long ago, and is left alone for now.
    Later,
}

/// Hand one program what it is owed, a batch at a time. The place it has
/// got to moves only when it says it took a batch (it ends with success):
/// after a failure or a crash of ours it is handed the same events again.
fn tell(store: &Store, program: &hook::Program) -> Result<Told> {
    let name = &program.name;
    let Some(mut at) = seen(store, name)? else {
        return Ok(Told::All(0)); // named while this command ran: the next one notices it
    };
    let mut failed = failure(store, name);
    if failed.as_ref().is_some_and(|f| now() < retry_at(store, f)) {
        return Ok(Told::Later);
    }
    let places = hook::Places::of(store);
    let limit = store.config_secs("aigit.eventTimeout", 60);
    let part = Some(name.as_str()).filter(|n| !n.is_empty());
    let scratch = hook::scratch(&store.dir, &format!("event-{}", part.unwrap_or("hook")))?;
    let mut told = 0;
    loop {
        let ask = events::Ask {
            since: at,
            limit: BATCH,
            ..Default::default()
        };
        let batch = events::events(store, &ask)?;
        let events = batch["events"].as_array().cloned().unwrap_or_default();
        let (Some(first), Some(last)) = (events.first(), events.last()) else {
            return Ok(Told::All(told));
        };
        let (first, last) = (first["seq"].as_i64(), last["seq"].as_i64().unwrap_or(at));
        store.durable_to(last)?;
        let input: String = events.iter().map(|event| format!("{event}\n")).collect();
        test_pause("tell");
        // It holds nothing of ours and may run any command of ours
        // (`hook::Called::OnEvent`).
        let why = match program.command(POINT, hook::Called::OnEvent, &places) {
            Err(why) => Some(why.message),
            Ok(mut cmd) => {
                cmd.current_dir(&store.git.common);
                store.git.rest(); // it may run for a while
                hook::run(cmd, &scratch, &input, limit, &|| Ok(false))?.failure(limit, 2000)
            }
        };
        let note = format!("{FAILED}:{name}");
        match why {
            None => {
                let seen_key = format!("{SEEN}:{name}");
                let last_text = last.to_string();
                store.set_metas(&[(&seen_key, &last_text), (&note, "")])?;
                at = last;
                told += events.len();
                failed = None; // a failure after this one is the first in a row
            }
            Some(why) => {
                let tries = failed.as_ref().and_then(|f| f["tries"].as_i64());
                let tries = tries.unwrap_or(0);
                let record = json!({"seq": first, "time": now(), "tries": tries + 1, "why": why});
                store.set_meta(&note, &record.to_string())?;
                return Ok(Told::Failed(told));
            }
        }
    }
}

/// Tell every program in `programs` what it is owed, all at once: one that
/// takes long (up to `aigit.eventTimeout`) holds up none of the others.
/// Each is told with a store of its own (a store is not shared between
/// threads); what each has been told is kept under its own name.
fn tell_all(store: &Store, programs: &[hook::Program]) -> Vec<(String, Result<Told>)> {
    if let [program] = programs {
        return vec![(program.shown(POINT), tell(store, program))];
    }
    let common = &store.git.common;
    store.git.rest();
    std::thread::scope(|scope| {
        let running: Vec<_> = programs
            .iter()
            .map(|program| {
                let told = scope.spawn(move || tell(&Store::open(common)?, program));
                (program.shown(POINT), told)
            })
            .collect();
        running
            .into_iter()
            .map(|(shown, told)| {
                let told = told
                    .join()
                    .unwrap_or_else(|_| err("internal", "送事件的线程异常退出"));
                (shown, told)
            })
            .collect()
    })
}

/// Hand over what is owed. One at a time: a second one returns at once.
/// `told`: how many events each program took.
pub fn run(store: &Store) -> Result<Value> {
    let mut told = Map::new();
    let mut skip = BTreeSet::new();
    loop {
        let lock = lock_at(&store.dir.join(LOCK))?;
        if !try_take(&lock)? {
            return Ok(json!({"running": true, "told": told}));
        }
        // Only the one holding the lock tells: what is in `tmp/` is left
        // by one that was killed.
        hook::sweep(&store.dir, "event-", std::time::Duration::ZERO);
        let programs: Vec<hook::Program> = hook::programs(store, POINT, KEY)?
            .into_iter()
            .filter(|program| !skip.contains(&program.name))
            .collect();
        let mut first_error = None;
        for (program, (shown, result)) in programs.iter().zip(tell_all(store, &programs)) {
            let count = match result {
                Ok(Told::All(count)) => count,
                Ok(Told::Failed(count)) => {
                    skip.insert(program.name.clone());
                    count
                }
                Ok(Told::Later) => {
                    skip.insert(program.name.clone());
                    0
                }
                Err(e) => {
                    skip.insert(program.name.clone());
                    first_error.get_or_insert(e);
                    0
                }
            };
            let sum = told.entry(shown).or_insert(json!(0));
            *sum = json!(sum.as_u64().unwrap_or(0) + count as u64);
        }
        drop(lock);
        if let Some(e) = first_error {
            return Err(e);
        }
        // Events may have come while we were letting go, to someone who found the lock taken.
        if !pending(store, &skip)? {
            return Ok(json!({"running": false, "told": told}));
        }
    }
}

/// After a command: if anyone is owed events, start a program that hands
/// them over. Nobody waits for it. While one is handing over none is
/// started: that one looks again before it ends (`run`), and what this
/// command left is there for it to find. Reuses `opened` when available.
pub fn kick(opened: Option<&Store>) {
    let Some(common) = TELLING.get() else {
        return;
    };
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return; // tests hand them over themselves
    }
    let fallback;
    let store = match opened.filter(|s| s.git.common == *common) {
        Some(store) => store,
        None => match Store::discover(common) {
            Ok(store) => {
                fallback = store;
                &fallback
            }
            Err(_) => return,
        },
    };
    if !pending(store, &BTreeSet::new()).unwrap_or(false) {
        return;
    }
    // Let go at once, before the one we start asks for it.
    let taken = |lock: File| matches!(try_take(&lock), Ok(false));
    if lock_at(&store.dir.join(LOCK)).is_ok_and(taken) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let at = common.to_string_lossy().into_owned();
    let log = store.dir.join("plugin.log");
    if let Err(e) = platform::spawn_detached(&exe, &["-C", &at, "plugin", "run"], common, &log) {
        eprintln!("aigit: 没能启动送事件的程序：{e}");
    }
}

/// Everyone named, at every point, and how each stands.
pub fn list(store: &Store) -> Result<Value> {
    let last = events::last_event(store)?;
    store.durable_to(last)?; // told: one may start counting from it
    let mut rows = vec![];
    for (point, key) in all_points() {
        for program in hook::programs(store, point, key)? {
            let mut row = json!({
                "point": point, "name": program.name, "program": program.shown(point),
                "path": program.path.as_ref().ok().map(|path| path.to_string_lossy().into_owned()),
                "problem": program.path.as_ref().err().map(|m| m.message.as_str()),
            });
            if point == POINT {
                let at = seen(store, &program.name)?;
                row["behind"] = json!(at.map_or(0, |at| (last - at).max(0)));
                row["failed"] = failure(store, &program.name).unwrap_or(Value::Null);
            }
            rows.push(row);
        }
    }
    Ok(json!({"plugins": rows, "last_event": last}))
}

pub fn list_text(listed: &Value) -> String {
    let line = |row: &Value| {
        let what = match row["point"].as_str() {
            Some(POINT) => "有事件时告诉",
            Some(plugin_status::POINT) => "问情况",
            _ => "落地前问",
        };
        let mut line = format!("{what} {}", s(&row["program"]));
        if let Some(problem) = row["problem"].as_str() {
            line.push_str(&format!("：{problem}"));
        }
        if let Some(behind) = row["behind"].as_i64().filter(|behind| *behind > 0) {
            line.push_str(&format!("，还有 {behind} 个事件没送"));
        }
        if let Some(why) = row["failed"]["why"].as_str() {
            let why = hook::tail(why.lines().last().unwrap_or(""), 200);
            line.push_str(&format!("，上次没送成：{why}"));
        }
        line
    };
    lines_or(&listed["plugins"], line, "没有登记的程序")
}

fn check_name(name: &str) -> Result<()> {
    if hook::plain(name) {
        return Ok(());
    }
    let shown = name.escape_debug();
    err(
        "usage",
        format!("插件名 {shown} 不能用：只能是字母、数字和 - _ .，以字母或数字开头"),
    )
}

/// The points a plugin can be registered at, and their keys: asked before a
/// landing, told of events, asked how it stands for `aigit status`.
fn all_points() -> [(&'static str, &'static str); 3] {
    [
        (queue::POINT, queue::KEY),
        (POINT, KEY),
        (plugin_status::POINT, plugin_status::KEY),
    ]
}

/// Which points `aigit plugin add|remove` is about.
#[derive(Clone, Copy, Default, clap::Args)]
pub struct Points {
    /// 落地前问它（aigit.preLand）
    #[arg(long)]
    pub pre_land: bool,
    /// 有事件时告诉它（aigit.onEvent）
    #[arg(long)]
    pub on_event: bool,
    /// aigit status 问它的情况（aigit.status）
    #[arg(long)]
    pub status: bool,
}

impl Points {
    /// The points chosen, with their keys; with none chosen and `default_all`, every one.
    fn chosen(self, default_all: bool) -> Result<Vec<(&'static str, &'static str)>> {
        let none = !self.pre_land && !self.on_event && !self.status;
        let wanted = [self.pre_land, self.on_event, self.status];
        let list: Vec<_> = all_points()
            .into_iter()
            .zip(wanted)
            .filter(|(_, on)| *on || (none && default_all))
            .map(|(point, _)| point)
            .collect();
        if list.is_empty() {
            return err(
                "usage",
                "请说明登记在哪个点：--on-event、--pre-land 或 --status（可以写几个）",
            );
        }
        Ok(list)
    }
}

/// Register plugin `name` on the chosen points in local git config
/// (idempotent), and write down where its program is now
/// (`hook::program_key`): every command finds that one, whatever its PATH.
/// Not found now, the one written down before stays; with none, it is
/// looked for on PATH each time.
pub fn add(common: &Path, name: &str, points: Points) -> Result<Value> {
    check_name(name)?;
    let list = points.chosen(false)?;
    let git = Git::new(common);
    let mut changed = false;
    for (_, key) in &list {
        if !git.config_local_all(key)?.iter().any(|v| v == name) {
            git.config_local_add(key, name)?;
            changed = true;
        }
    }
    let key = hook::program_key(name);
    let before = git.config_local_all(&key)?.pop();
    let found = platform::find_program(&format!("aigit-{name}"));
    let found = found.map(|path| path.to_string_lossy().into_owned());
    if let Some(path) = &found
        && before.as_ref() != Some(path)
    {
        git.config_local_set(&key, path)?;
        changed = true;
    }
    let points: Vec<&str> = list.iter().map(|(p, _)| *p).collect();
    Ok(json!({
        "name": name,
        "installed": true,
        "changed": changed,
        "points": points,
        "program": found.or(before),
    }))
}

/// Remove plugin `name` from the chosen points (every one if none is
/// given). Off every point, where its program is is forgotten too.
pub fn remove(common: &Path, name: &str, points: Points) -> Result<Value> {
    check_name(name)?;
    let list = points.chosen(true)?;
    let git = Git::new(common);
    let pattern = format!("^[ \t]*{}[ \t]*$", name.replace('.', r"\."));
    let mut changed = false;
    for (_, key) in &list {
        if git.config_local_all(key)?.iter().any(|v| v == name) {
            git.config_local_unset_all(key, Some(&pattern))?;
            changed = true;
        }
    }
    let mut left = false;
    for (_, key) in all_points() {
        left |= git.config_local_all(key)?.iter().any(|v| v == name);
    }
    let key = hook::program_key(name);
    if !left && !git.config_local_all(&key)?.is_empty() {
        git.config_local_unset_all(&key, None)?;
    }
    // Registered in a configuration other than this repository's (global,
    // system, an include): `plugin` does not write there, so it is still
    // asked or told. Said, not passed over.
    let mut still = vec![];
    for (point, key) in &list {
        if git.config_all(key)?.iter().any(|v| v == name) {
            still.push(*point);
        }
    }
    // Off `on-event` everywhere: where it had got to and its last failure
    // go, so that added again it starts from then (`notice`), not from here
    // with what came in between and an old wait before the next try.
    if !git.config_all(KEY)?.iter().any(|v| v == name)
        && let Ok(store) = Store::open(common)
    {
        let seen_key = format!("{SEEN}:{name}");
        let failed_key = format!("{FAILED}:{name}");
        store.delete_metas(&[&seen_key, &failed_key])?;
    }
    let points: Vec<&str> = list.iter().map(|(p, _)| *p).collect();
    Ok(json!({
        "name": name,
        "installed": !still.is_empty(),
        "changed": changed,
        "points": points,
        "still": still,
    }))
}

fn point_keys(points: &Value) -> String {
    let said: Vec<&str> = points
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let keys: Vec<&str> = all_points()
        .into_iter()
        .filter(|(point, _)| said.contains(point))
        .map(|(_, key)| key)
        .collect();
    keys.join("、")
}

pub fn add_text(r: &Value) -> String {
    let (name, keys) = (s(&r["name"]), point_keys(&r["points"]));
    if r["changed"] == true {
        format!("已把插件 {name} 登记到 {keys}")
    } else {
        format!("插件 {name} 已经登记在 {keys}")
    }
}

pub fn remove_text(r: &Value) -> String {
    let (name, keys) = (s(&r["name"]), point_keys(&r["points"]));
    let mut text = if r["changed"] == true {
        format!("已从 {keys} 撤掉插件 {name}")
    } else {
        format!("插件 {name} 没有登记在本仓库的 {keys}")
    };
    if r["still"].as_array().is_some_and(|still| !still.is_empty()) {
        let still = point_keys(&r["still"]);
        text.push_str(&format!(
            "；{still} 里还有它，登记在本仓库以外的配置里（全局、系统或 include），要在那里撤掉"
        ));
    }
    text
}

/// `aigit <name> …` for a name we do not know runs the plugin of that name:
/// the program `aigit-<name>`, found the way the plugins named for a point
/// are (`hook::locate`), so that one plugin is the same program wherever it
/// is called from. Returns the plugin's exit code.
pub fn run_external(dir: &Path, switched_dir: bool, args: &[OsString]) -> Result<i32> {
    let name = args
        .first()
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();
    let program = format!("aigit-{name}");
    if !hook::plain(&name) {
        return err("usage", format!("不认识的命令：{name}"));
    }
    // Inside a repository, where its registration says (`hook::locate`).
    let found = match Store::common_dir(dir) {
        Ok(common) => hook::locate(&Git::new(&common), &name).map_err(|m| m.message),
        Err(_) => platform::find_program(&program).ok_or_else(|| format!("没有找到程序 {program}")),
    };
    let path = match found {
        Ok(path) => path,
        // Its own code: a caller can tell "no such plugin" from a plugin
        // that refused its arguments (`usage`).
        Err(why) => {
            let text = format!("不认识的命令：{name}（{why}）");
            let data = json!({"name": name, "program": program});
            return Err(Error::new("plugin_not_found", text).with(data));
        }
    };
    let mut cmd = platform::hook_command(&path);
    cmd.args(&args[1.min(args.len())..]).current_dir(dir);
    hook::as_command(&mut cmd, switched_dir);
    match cmd.status() {
        Ok(status) => Ok(status.code().unwrap_or(1)),
        Err(e) => err("usage", format!("没能运行 {}：{e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::wait;

    #[test]
    fn a_program_that_keeps_failing_is_tried_less_and_less_often() {
        assert_eq!(
            [0, 1, 2, 3].map(|tries| wait(60, tries)),
            [60, 60, 120, 240]
        );
        assert_eq!(wait(60, 7), 3600);
        assert_eq!(wait(60, 1000), 3600);
        assert_eq!(wait(0, 5), 0);
        assert_eq!(wait(7200, 3), 7200);
    }
}
