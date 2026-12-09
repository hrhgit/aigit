//! `aigit agent status`: for each work directory, what waits to be handed
//! to its agent, the alarms, and how many landing moments a conflict with
//! main has cost it. Alarms that depend on time or on the session are
//! worked out when asked. Each directory also lists the paths its session
//! read and its change wrote (`footprint.rs`); `--path` keeps only the
//! directories that read or wrote the given paths.

use super::alarms;
use super::caught_up;
use super::config::Config;
use super::footprint::{self, Footprint};
use super::look::LandingView;
use super::outcome;
use super::place::{self, Place};
use super::run::now;
use super::state::{self, DirState, ReadResult};
use super::tell::failure;
use super::word::CORE;
use aigit_plugin_kit::center;
use aigit_plugin_kit::fsutil::DirMap;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

/// Set by `aigit status` when collecting plugin alarms and held words
/// (`crates/aigit/src/plugin_status.rs`); that caller never reads per-dir
/// `read`/`wrote` footprints, so skipping `footprint::of_all` avoids spawning
/// any `aigit` or `git diff` subprocesses.
const IN_PLUGIN_STATUS: &str = "AIGIT_IN_PLUGIN_STATUS";

pub fn status(cwd: &Path, args: &[String]) -> Value {
    let Some(place) = Place::locate_repo(cwd) else {
        return failure("not_aigit", "这里不是用着 aigit 的仓库");
    };
    let wanted = match footprint::wanted(&place, args) {
        Ok(wanted) => wanted,
        Err(e) => return failure("usage", e),
    };
    let installed = match is_installed(&place) {
        Ok(installed) => installed,
        Err(e) => return failure("config", e),
    };
    let data = place.data();
    // Read-only: event updates (`main`, conflicts, finished landings, queue
    // alarms) are already persisted by `on-event` and hooks, so `status` never
    // spawns per-directory refreshes. Uses the single `scan_all` read path:
    // old formats are ignored, concurrent removals are skipped, only unparseable
    // or unreadable files count as corrupt, and deleted directories are omitted
    // (their unlanded work belongs to kernel `aigit status`).
    let mut states = Vec::new();
    let mut corrupt = 0usize;
    for entry in state::scan_all(&data) {
        match entry.result {
            Ok(ReadResult::Ok(st)) => {
                if Path::new(&st.dir).is_dir() {
                    states.push(*st);
                }
            }
            Ok(ReadResult::Missing | ReadResult::OldFormat { .. }) => {}
            Ok(ReadResult::Corrupt { .. }) | Err(_) => corrupt += 1,
        }
    }
    states.sort_by(|a, b| a.dir.cmp(&b.dir));
    let fast_plugin = std::env::var_os(IN_PLUGIN_STATUS).is_some() && wanted.is_empty();
    let views = fetch_kernel_views(&place, &states, fast_plugin);
    let view_of = |s: &DirState| views.as_ref().and_then(|m| m.get(Path::new(&s.dir)));
    let dirs: Vec<Value> = if fast_plugin {
        states
            .iter()
            .map(|s| dir_json(&place, s, view_of(s), None))
            .collect()
    } else {
        let prints = footprint::of_all(&place, &states);
        states
            .iter()
            .zip(&prints)
            .filter(|(_, f)| wanted.is_empty() || f.touches(&wanted))
            .map(|(s, f)| dir_json(&place, s, view_of(s), Some(f)))
            .collect()
    };
    let labels = dir_labels(&dirs);
    let mut order: Vec<usize> = (0..dirs.len()).collect();
    // Place the caller's own work directory first in top-level `alarms`/`held`
    // so `aigit status` (which caps displayed alarms) always shows local alarms
    // before sibling worktrees (followups #101).
    if dirs.len() > 1
        && dirs.iter().any(|d| {
            d["alarms"].as_array().is_some_and(|a| !a.is_empty())
                || d["held"].as_array().is_some_and(|h| !h.is_empty())
        })
    {
        order.sort_by_key(|&i| {
            let p = dirs[i]["dir"].as_str().unwrap_or("");
            let is_cur =
                p == place.root.to_string_lossy() || place::same_dir(Path::new(p), &place.root);
            (!is_cur, i)
        });
    }
    let mut all_alarms = Vec::new();
    let mut all_held = Vec::new();
    for i in order {
        let dir = &dirs[i];
        let dir_path = dir["dir"].clone();
        let label = &labels[i];
        for alarm in dir["alarms"].as_array().into_iter().flatten() {
            let mut item = alarm.clone();
            if let Some(obj) = item.as_object_mut() {
                obj.insert("dir".to_string(), dir_path.clone());
                if !label.is_empty()
                    && let Some(text) = obj.get("text").and_then(Value::as_str)
                {
                    obj.insert("text".to_string(), json!(format!("目录 {label}：{text}")));
                }
            }
            all_alarms.push(item);
        }
        for h in dir["held"].as_array().into_iter().flatten() {
            all_held.push(h.clone());
        }
    }
    if corrupt > 0 {
        all_alarms.push(json!({
            "kind": "corrupt_state",
            "text": format!("{corrupt} 个状态文件损坏，下次 hook 会自动重建"),
        }));
    }
    json!({"ok": true, "installed": installed, "dirs": dirs, "alarms": all_alarms, "held": all_held})
}

fn is_installed(place: &Place) -> Result<bool, String> {
    let mut cmd = aigit_plugin_kit::git::command_for(&place.repo_dirs());
    cmd.args([
        "config",
        "--null",
        "--get-regexp",
        r"^aigit\.(onevent|status)$",
    ]);
    let out = aigit_plugin_kit::git::output(&mut cmd, None).map_err(|e| e.message)?;
    if out.code != 0 && out.code != 1 {
        return Err(format!("读配置失败：{}", out.stderr.trim()));
    }
    let pairs: Vec<(String, String)> = out
        .records()
        .into_iter()
        .map(|rec| match rec.split_once('\n') {
            Some((k, v)) => (k.to_string(), v.to_string()),
            None => (rec, String::new()),
        })
        .collect();
    let has_on_event = pairs
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("aigit.onevent") && v.trim() == "agent");
    let has_status = pairs
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("aigit.status") && v.trim() == "agent");
    Ok(has_on_event && has_status)
}

/// Concise label for each directory in `dirs`: basename when unique across all
/// entries, otherwise the full path (followups #101).
fn dir_labels(dirs: &[Value]) -> Vec<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let bases: Vec<Option<String>> = dirs
        .iter()
        .map(|d| {
            let p = d["dir"].as_str()?;
            let name = Path::new(p).file_name()?.to_string_lossy().into_owned();
            if name.is_empty() {
                None
            } else {
                *counts.entry(name.clone()).or_default() += 1;
                Some(name)
            }
        })
        .collect();
    dirs.iter()
        .zip(bases)
        .map(|(d, base)| match base {
            Some(name) if counts.get(&name).copied().unwrap_or(0) == 1 => name,
            _ => d["dir"].as_str().unwrap_or("").to_string(),
        })
        .collect()
}

/// Fetch live kernel [`LandingView`]s once via `aigit dirs --status --json`.
/// In `AIGIT_IN_PLUGIN_STATUS=1` fast mode, only queries the kernel when some
/// directory with an open change is ended, idle, or has a dormant caught-up
/// candidate so active worktrees stay O(0) git subprocesses.
fn fetch_kernel_views(
    place: &Place,
    states: &[DirState],
    fast_plugin: bool,
) -> Option<DirMap<LandingView>> {
    if states.is_empty() {
        return None;
    }
    if fast_plugin {
        let t = now();
        let needs_check = states.iter().any(|s| {
            if s.repo.change.is_none() {
                return false;
            }
            if s.session.ended.is_some()
                || s.session.idle.is_idle()
                || s.landing.reported_env_entry.is_some()
                || s.inbox
                    .words
                    .iter()
                    .any(|w| w.from == CORE && outcome::is_land_env_key(&w.key))
            {
                return true;
            }
            let has_caught_up = s
                .inbox
                .words
                .iter()
                .any(|w| !w.finished() && w.from == CORE && caught_up::is_key(&w.key));
            has_caught_up
                && t.saturating_sub(s.session.last_hook) >= Config::load_for(place).alarm_after
        });
        if !needs_check {
            return None;
        }
    }
    center::command_json(&place.root, &["dirs", "--status"])
        .ok()
        .map(|resp| LandingView::from_dirs_status(&resp).0)
}

/// Words not finished yet, the core's and other plugins', with whose they are
/// (`owner`: `null` nobody's yet, `""` the main agent, else a subagent).
/// `reason` is `unconfirmed` while words wait for their teller (told for
/// an older version or main, or being checked again; see `premise.rs`),
/// else `waiting`.
fn held(place: &Place, s: &DirState, view: Option<&LandingView>, t: u64) -> Vec<Value> {
    if !s.inbox.words.iter().any(|w| !w.finished()) {
        return Vec::new();
    }
    let has_caught_up = s
        .inbox
        .words
        .iter()
        .any(|w| !w.finished() && w.from == CORE && caught_up::is_key(&w.key));
    let dormant_caught_up = has_caught_up
        && (s.session.ended.is_some()
            || s.is_idle_without_work(view, t, || Config::load_for(place).alarm_after));
    let wait = if s.inbox.words.iter().any(|w| s.awaits(w)) {
        Config::load_for(place).wait
    } else {
        Default::default()
    };
    s.inbox
        .words
        .iter()
        .filter(|w| {
            !w.finished() && !(dormant_caught_up && w.from == CORE && caught_up::is_key(&w.key))
        })
        .map(|w| {
            let reason = if s.is_unconfirmed(w, wait, t) {
                "unconfirmed"
            } else {
                "waiting"
            };
            json!({
                "dir": s.dir,
                "key": w.key,
                "todo": w.todo,
                "paths": w.paths,
                "text": w.text,
                "reason": reason,
                "since": w.since,
                "from": w.from,
                "owner": w.owner,
                "version": w.version(),
                "main": w.main(),
                "checking": w.checking(),
            })
        })
        .collect()
}

fn dir_json(
    place: &Place,
    s: &DirState,
    view: Option<&LandingView>,
    print: Option<&Footprint>,
) -> Value {
    let t = now();
    let held = held(place, s, view, t);
    let alarms: Vec<Value> = alarms::compute(s, view, t, || Config::load_for(place).alarm_after)
        .into_iter()
        .map(|a| json!({"kind": a.kind, "text": a.text, "since": a.since}))
        .collect();
    let conflict = s
        .repo
        .main_conflict
        .as_ref()
        .map(|c| json!({"paths": c.paths, "count": c.count, "since": c.since}));
    let landing: Vec<Value> = view
        .and_then(|v| v.last_entry.as_ref())
        .filter(|e| e.kind == "land" && e.is_active())
        .map(|e| vec![json!({"entry": e.entry, "version": e.version, "state": e.state})])
        .unwrap_or_default();
    let woken = s
        .session
        .woken
        .as_ref()
        .map(|w| json!({"at": w.at, "ok": w.ok, "why": w.why}));
    let (read, read_error, wrote, wrote_error) = match print {
        Some(f) => (
            f.read.as_ref().ok(),
            f.read.as_ref().err(),
            f.wrote.as_ref().ok(),
            f.wrote.as_ref().err(),
        ),
        None => (None, None, None, None),
    };
    json!({
        "dir": s.dir,
        "session": s.session.id,
        "session_ended": s.session.ended,
        "last_hook": s.session.last_hook,
        "idle": s.session.idle.since(),
        "woken": woken,
        "held": held,
        "alarms": alarms,
        "blocked": s.repo.blocked,
        "main_conflict": conflict,
        "landing": landing,
        "recovered": s.recovered,
        "read": read,
        "read_error": read_error,
        "wrote": wrote,
        "wrote_error": wrote_error,
    })
}

/// The same, for people.
pub fn text(value: &Value) -> String {
    let mut lines = Vec::new();
    for dir in value["dirs"].as_array().into_iter().flatten() {
        let blocked = dir["blocked"].as_u64().unwrap_or(0);
        lines.push(format!(
            "{}：{} 条话没送，因和主干冲突没能落地 {blocked} 次",
            dir["dir"].as_str().unwrap_or(""),
            dir["held"].as_array().map_or(0, Vec::len)
        ));
        let count = |key: &str| dir[key].as_array().map_or(0, Vec::len);
        let (read, wrote) = (count("read"), count("wrote"));
        if read + wrote > 0 {
            lines.push(format!("  读过 {read} 个路径，改动碰了 {wrote} 个"));
        }
        for key in ["read_error", "wrote_error"] {
            if let Some(e) = dir[key].as_str() {
                lines.push(format!("  查不到：{e}"));
            }
        }
        for alarm in dir["alarms"].as_array().into_iter().flatten() {
            lines.push(format!("  警报：{}", alarm["text"].as_str().unwrap_or("")));
        }
        if dir["woken"]["ok"] == false {
            let why = dir["woken"]["why"].as_str().unwrap_or("");
            lines.push(format!("  叫醒失败：{why}"));
        }
        for p in dir["held"].as_array().into_iter().flatten() {
            let mut how = if p["todo"] == true {
                "要办".to_string()
            } else {
                "附注".to_string()
            };
            if p["reason"] == "unconfirmed" {
                how.push_str("，等说话的插件核对");
            }
            let paths: Vec<&str> = p["paths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let msg = p["text"].as_str().unwrap_or("");
            if paths.is_empty() {
                lines.push(format!("  {how}：{msg}"));
            } else {
                lines.push(format!("  {how}（{}）：{msg}", paths.join("、")));
            }
        }
    }
    for alarm in value["alarms"].as_array().into_iter().flatten() {
        if alarm.get("dir").is_none()
            && let Some(text) = alarm["text"].as_str()
        {
            lines.push(format!("警报：{text}"));
        }
    }
    if lines.is_empty() {
        "还没有 agent 在这个仓库里干过活".into()
    } else {
        lines.join("\n")
    }
}
