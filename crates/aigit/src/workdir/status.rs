//! Read-only status for a checkout or a bare center.
use super::report::{ReportMode, report_listing};
use super::{Outcome, WorkDir, reverted_status, view};
use crate::center::Center;
use crate::queue::alarms as queue_alarms;
use crate::{mainhook, mirror, notes, plugin_status};
use aigit_core::error::Result;
use serde_json::{Value, json};
use std::path::Path;

pub fn record_status_command(center: &Center, dir: &Path) -> Result<Value> {
    let mut report = match WorkDir::open_readonly(center, dir) {
        Ok(mut wd) => {
            let main = center.main_info(true)?.main;
            let id = super::origin::dir_id(&wd.gitdir);
            json!({"dir_id": id, "record": wd.check_record(center, &main).report()})
        }
        Err(error)
            if error.code == "not_a_workdir" && center.git.config_bool("core.bare", false) =>
        {
            json!({"dir_id": null, "record": null})
        }
        Err(error) => return Err(error),
    };
    crate::queue::record_gap::add_status(center, &mut report)?;
    Ok(report)
}

/// `aigit status [--no-plugins] [--all-reverted]`: gather workdir (or bare
/// center), mirror, hook, notes, overdue queue alarms, and (after releasing
/// the workdir lock) plugin status reports. In a bare repository, returns the
/// center portion (main, queue, alarms, plugins) with workdir fields set to
/// `null`. `all_reverted` lists every reverted landing, not just the newest.
pub fn status_command(
    center: &Center,
    dir: &Path,
    no_plugins: bool,
    all_reverted: bool,
) -> Result<Value> {
    let (mut r, plugin_cwd) = match WorkDir::open_readonly(center, dir) {
        Ok(mut wd) => {
            let limit = (!all_reverted).then_some(reverted_status::SHOWN);
            let out = Outcome::default();
            let r = report_listing(center, &mut wd, out, ReportMode::Status, limit)?;
            (r, wd.root)
        }
        Err(e) if e.code == "not_a_workdir" && center.git.config_bool("core.bare", false) => {
            (center_status(center)?, center.git.common.clone())
        }
        Err(error) => return Err(error),
    };
    if let Some(hook) = mainhook::status(center, &plugin_cwd)? {
        r["main_hook"] = hook;
    }
    crate::queue::record_gap::add_status(center, &mut r)?;
    let main = r["main"].as_str().map(str::to_string);
    r["main_note"] =
        notes::on_main(center, main.as_deref()).unwrap_or_else(|e| json!({"error": e.message}));
    r["queue_alarms"] = json!(queue_alarms(center, center.last_wanted())?);
    // Release the workdir lock before invoking plugins so any plugin
    // inspecting this workdir cannot deadlock on it.
    let (plugins, plugin_path_warnings) = if no_plugins || plugin_status::in_plugin_status() {
        (json!([]), json!([]))
    } else {
        (
            plugin_status::collect(center, &plugin_cwd)?,
            plugin_status::path_warnings(center),
        )
    };
    r["plugins"] = plugins;
    r["plugin_path_warnings"] = plugin_path_warnings;
    Ok(r)
}

fn center_status(center: &Center) -> Result<Value> {
    let info = center.main_info(true)?;
    let mirror = mirror::state_at(center, Some(&info.main))?;
    let queue = view::cli_queue(&center.ask(json!({"op": "queue", "all": false}))?);
    Ok(json!({
        "workdir": null, "dir_id": null, "branch": null, "main": info.main,
        "machine": info.machine, "merge_rules": info.merge_rules, "base": null,
        "head": null, "behind": null, "mirror": mirror, "queue": queue["entries"],
        "status": null, "record": null, "record_dirs": [], "unpublished": null,
        "git_locks": super::git_locks::observed(
            &center.git.common, &center.git.common, Some(&mirror::branch::branch_ref(center))
        ),
        "unfinished_write": false, "unfinished_write_detail": null,
        "reverted": [], "reverted_total": 0, "reverted_superseded": 0,
        "reverted_skipped": 0, "missed_landing": null, "events": [],
    }))
}
