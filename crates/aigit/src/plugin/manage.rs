//! Plugin registration (`aigit plugin ls|add|remove`) and external subcommand
//! dispatch (`aigit <name> …`).
use super::events;
use super::exec;
use super::locate;
use super::pre_land;
use crate::center::{Center, CliDb};
use crate::plugin_status;
use crate::text::{lines_or, s};
use aigit_core::error::{Error, Result, err};
use aigit_core::{Git, platform};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;

/// Everyone named, at every point, and how each stands.
pub(crate) fn list(center: &Center) -> Result<Value> {
    let last = center.main_info(false)?.last_event;
    let mut rows = vec![];
    for (point, key) in all_points() {
        for program in exec::programs(center, point, key)? {
            let mut row = json!({
                "point": point, "name": program.name, "program": program.shown(point),
                "path": program.path.as_ref().ok().map(|path| path.to_string_lossy().into_owned()),
                "problem": program.path.as_ref().err().map(|m| m.message.as_str()),
            });
            if point == events::POINT {
                let status = events::subscriber_status(center, &program.name, last)?;
                row["behind"] = json!(status.behind);
                row["failed"] = status.failed.unwrap_or(Value::Null);
                row["events"] = json!(status.events);
            }
            rows.push(row);
        }
    }
    Ok(json!({"plugins": rows, "last_event": last}))
}

pub(crate) fn list_text(listed: &Value) -> String {
    let line = |row: &Value| {
        let what = match row["point"].as_str() {
            Some(events::POINT) => "有事件时告诉",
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
            let why = exec::tail(why.lines().last().unwrap_or(""), 200);
            line.push_str(&format!("，上次没送成：{why}"));
        }
        line
    };
    lines_or(&listed["plugins"], line, "没有登记的程序")
}

/// The points a plugin can be registered at, and their keys: asked before a
/// landing, told of events, asked how it stands for `aigit status`.
pub(crate) fn all_points() -> [(&'static str, &'static str); 3] {
    [
        (pre_land::POINT, pre_land::KEY),
        (events::POINT, events::KEY),
        (plugin_status::POINT, plugin_status::KEY),
    ]
}

/// Which points `aigit plugin add|remove` is about.
#[derive(Clone, Copy, Default, clap::Args)]
pub(crate) struct Points {
    /// 落地前问它（aigit.preLand）
    #[arg(long)]
    pre_land: bool,
    /// 有事件时告诉它（aigit.onEvent）
    #[arg(long)]
    on_event: bool,
    /// aigit status 问它的情况（aigit.status）
    #[arg(long)]
    status: bool,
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
/// (idempotent), optionally record subscribed `events` under
/// `aigit.<name>.events` (requires `--on-event`), and write down where its
/// program is now, unless pinned or the installer will commit the path itself.
pub(crate) fn add(common: &Path, name: &str, points: Points, events: &[String]) -> Result<Value> {
    exec::check_plain("插件名", name)?;
    let list = points.chosen(false)?;
    if !events.is_empty() && !points.on_event {
        return err("usage", "--events 只能和 --on-event 一起用");
    }
    let mut want_events = Vec::new();
    for kind in events {
        exec::check_plain("事件种类", kind)?;
        if !want_events.contains(kind) {
            want_events.push(kind.clone());
        }
    }
    let git = Git::new(common);
    let pinned = git.config(&locate::program_key(name))?;
    if let Some(path) = &pinned
        && !Path::new(path).is_file()
    {
        return err(
            "config",
            format!(
                "配置 {} 的程序 {path} 不在了，请修复路径或移除该配置",
                locate::program_key(name)
            ),
        );
    }
    let was_on_event = points.on_event && git.config_all(events::KEY)?.iter().any(|v| v == name);
    let mut changed = false;
    let ev_key = locate::events_key(name);
    if !want_events.is_empty() {
        let before_events = git.config_local_all(&ev_key)?;
        if before_events != want_events {
            if !before_events.is_empty() {
                git.config_local_unset_all(&ev_key, None)?;
            }
            for kind in &want_events {
                git.config_local_add(&ev_key, kind)?;
            }
            changed = true;
        }
    }
    let key = locate::registered_key(name);
    let before = git.config_local_all(&key)?.pop();
    let defer = std::env::var_os("AIGIT_DEFER_PROGRAM").is_some_and(|v| v == name);
    let record = !defer && pinned.is_none();
    let found = if !record {
        pinned
    } else {
        // Reinstalling a plugin must keep the executable that handled the request.
        before
            .as_ref()
            .filter(|path| Path::new(path).is_file())
            .cloned()
            .or_else(|| {
                locate::find_plugin(&git, name).map(|path| path.to_string_lossy().into_owned())
            })
    };
    for (_, key) in &list {
        if !git.config_local_all(key)?.iter().any(|v| v == name) {
            git.config_local_add(key, name)?;
            changed = true;
        }
    }
    if record
        && let Some(path) = &found
        && before.as_ref() != Some(path)
    {
        git.config_local_set(&key, path)?;
        changed = true;
    }
    let points_list: Vec<&str> = list.iter().map(|(p, _)| *p).collect();
    let mut out = json!({
        "name": name,
        "installed": true,
        "changed": changed,
        "points": points_list,
        "program": found.or(before),
    });
    if points.on_event {
        if crate::center::is_initialized(common) {
            let center = Center::open(common)?;
            events::on_registered(&center, name, !was_on_event)?;
        }
        out["events"] = json!(git.config_all(&ev_key)?);
    }
    Ok(out)
}

/// Remove plugin `name` from the chosen points (every one if none is
/// given). Also removes `aigit.<name>.events` when removing `on-event`,
/// and forgets
/// `aigit.<name>.registered` once off every point.
pub(crate) fn remove(common: &Path, name: &str, points: Points) -> Result<Value> {
    exec::check_plain("插件名", name)?;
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
    let removing_on_event = list.iter().any(|(p, _)| *p == events::POINT);
    if removing_on_event {
        let ev_key = locate::events_key(name);
        if !git.config_local_all(&ev_key)?.is_empty() {
            git.config_local_unset_all(&ev_key, None)?;
            changed = true;
        }
    }
    let mut left = false;
    for (_, key) in all_points() {
        left |= git.config_local_all(key)?.iter().any(|v| v == name);
    }
    let key = locate::registered_key(name);
    if !left && !git.config_local_all(&key)?.is_empty() {
        git.config_local_unset_all(&key, None)?;
        changed = true;
    }
    let mut still = vec![];
    for (point, key) in &list {
        if git.config_all(key)?.iter().any(|v| v == name) {
            still.push(*point);
        }
    }
    let off_on_event = !git.config_all(events::KEY)?.iter().any(|v| v == name);
    let cli_path = common.join("aigit").join("cli").join("state.db");
    if cli_path.is_file() {
        let mut drop_keys = Vec::new();
        if off_on_event {
            drop_keys.extend(events::state_keys(name));
        }
        if !git.config_all(pre_land::KEY)?.iter().any(|v| v == name) {
            drop_keys.push(pre_land::health_key(name));
        }
        if !drop_keys.is_empty() {
            let cli = CliDb::new(cli_path);
            let refs: Vec<&str> = drop_keys.iter().map(String::as_str).collect();
            cli.delete_many(&refs)?;
        }
    }
    if removing_on_event && off_on_event {
        events::cleanup_removed_scratch(&common.join("aigit"), name);
    }
    let points_list: Vec<&str> = list.iter().map(|(p, _)| *p).collect();
    Ok(json!({
        "name": name,
        "installed": !still.is_empty(),
        "changed": changed,
        "points": points_list,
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

pub(crate) fn add_text(r: &Value) -> String {
    let (name, keys) = (s(&r["name"]), point_keys(&r["points"]));
    if r["changed"] == true {
        format!("已把插件 {name} 登记到 {keys}")
    } else {
        format!("插件 {name} 已经登记在 {keys}")
    }
}

pub(crate) fn remove_text(r: &Value) -> String {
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

/// Resolve the `Git` handle used to read `aigit.pluginPath` for commands run in `dir`.
fn git_for_dir(dir: &Path) -> Option<Git> {
    match Center::common_dir(dir) {
        Ok(common) => Some(Git::new(&common)),
        Err(_) if dir.is_dir() => Some(Git::around(dir)),
        Err(_) => None,
    }
}

/// Resolve the caller before opening the center: whoami may itself query it.
/// Explicit stamps, including an empty stamp, take precedence.
pub(crate) fn identify_caller(dir: &Path) {
    if std::env::var_os("AIGIT_AGENT").is_some() || std::env::var_os("AIGIT_DIR").is_some() {
        return;
    }
    let git = git_for_dir(dir);
    let Ok(path) = locate::locate(git.as_ref(), "agent") else {
        return;
    };
    let mut cmd = platform::hook_command(&path);
    cmd.args(["whoami", "--json"]).current_dir(dir);
    exec::as_command(&mut cmd, true);
    let Ok(out) = cmd.output() else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let Ok(reply) = serde_json::from_slice::<Value>(&out.stdout) else {
        return;
    };
    if reply["ok"] == true
        && let Some(agent) = reply["agent"].as_str()
        && let Some((host, session)) = agent.split_once('/')
        && aigit_core::names::plain(host)
        && !session.is_empty()
        && session.trim() == session
        && !session.contains(['\n', '\r', '\0'])
    {
        // SAFETY: dispatch runs before any CLI workers start.
        unsafe { std::env::set_var("AIGIT_AGENT", agent) };
    }
}

/// Discover installed `aigit-<name>` external commands visible from `dir`,
/// using the exact same `Git` handle and directory search list as `run_external`.
pub(crate) fn external_commands(dir: &Path, builtins: &HashSet<&str>) -> Vec<String> {
    let git = git_for_dir(dir);
    locate::discover_external_commands(git.as_ref(), builtins)
}

/// `aigit <name> …` for a name we do not know runs the plugin of that name:
/// the program `aigit-<name>`, found the way the plugins named for a point
/// are (`locate::locate`), so that one plugin is the same program wherever it
/// is called from. Returns the plugin's exit code.
pub(crate) fn run_external(dir: &Path, switched_dir: bool, args: &[OsString]) -> Result<i32> {
    let name = args
        .first()
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();
    let program = format!("aigit-{name}");
    if !exec::plain(&name) {
        return err("usage", format!("不认识的命令：{name}"));
    }
    let git = git_for_dir(dir);
    let path = match locate::locate(git.as_ref(), &name) {
        Ok(path) => path,
        Err(why) => {
            let text = super::unknown::format_missing_command(git.as_ref(), &name, args, &why);
            let data = json!({"name": name, "program": program});
            return Err(Error::new("plugin_not_found", text).with(data));
        }
    };
    let mut cmd = platform::hook_command(&path);
    cmd.args(&args[1.min(args.len())..]).current_dir(dir);
    exec::as_command(&mut cmd, switched_dir);
    match cmd.status() {
        Ok(status) => Ok(status.code().unwrap_or(1)),
        Err(e) => err("usage", format!("没能运行 {}：{e}", path.display())),
    }
}
