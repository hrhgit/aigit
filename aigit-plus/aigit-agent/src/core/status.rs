//! `aigit agent status`: for each work directory, what waits to be handed
//! to its agent, the alarms, and how many landing moments a conflict with
//! main has cost it. Alarms that depend on time or on the session are
//! worked out when asked. Each directory also lists the paths its session
//! read and its change wrote (`footprint.rs`); `--path` keeps only the
//! directories that read or wrote the given paths.

use super::alarms;
use super::caught_up;
use super::config::Config;
use super::delivery::note::{CORE, Note, RecipientSpec, path_matches};
use super::delivery::refresh;
use super::footprint::{self, Footprint};
use super::hold;
use super::landing;
use super::place::{self, Place};
use super::run::now;
use super::snapshot::LandingView;
use super::state::{self, DirState, ReadResult};
use super::tell::failure;
use aigit_plugin_kit::center;
use aigit_plugin_kit::fsutil::DirMap;
use serde_json::{Value, json};
use std::collections::BTreeSet;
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
    let registration = match aigit_plugin_kit::aigit::check_points_in_dirs(
        &place.repo_dirs(),
        super::NAME,
        super::REGISTER_POINTS,
        "aigit agent install",
    ) {
        Ok(reg) => reg,
        Err(e) => return failure("config", e.message),
    };
    let installed = registration.complete;
    let data = place.data();
    let read_at = now();
    let scanned = scan_states(&data);
    let states = scanned.states;
    let fast_plugin = std::env::var_os(IN_PLUGIN_STATUS).is_some() && wanted.is_empty();
    let views = fetch_kernel_views(&place, &states, fast_plugin, read_at);
    let view_of = |s: &DirState| views.as_ref().and_then(|m| m.get(Path::new(&s.dir)));
    let settled_of = |s: &DirState| {
        s.has_publish_failed() && refresh::probe_dir_publish_settled(Path::new(&s.dir))
    };
    let entries: Vec<DirReport> = if fast_plugin {
        states
            .iter()
            .map(|s| dir_json(&place, s, view_of(s), settled_of(s), None, read_at))
            .collect()
    } else {
        let prints = footprint::of_all(&place, &states);
        states
            .iter()
            .zip(&prints)
            .filter(|(_, f)| wanted.is_empty() || f.touches(&wanted))
            .map(|(s, f)| dir_json(&place, s, view_of(s), settled_of(s), Some(f), read_at))
            .collect()
    };
    let mut order: Vec<usize> = (0..entries.len()).collect();
    // Place the caller's own work directory first in top-level `alarms`/`held`
    // so `aigit status` (which caps displayed alarms) always shows local alarms
    // before sibling worktrees.
    if entries.len() > 1
        && entries.iter().any(|e| {
            e.json["alarms"].as_array().is_some_and(|a| !a.is_empty()) || !e.top_held.is_empty()
        })
    {
        order.sort_by_key(|&i| {
            let p = entries[i].json["dir"].as_str().unwrap_or("");
            let is_cur =
                p == place.root.to_string_lossy() || place::same_dir(Path::new(p), &place.root);
            (!is_cur, i)
        });
    }
    let mut all_alarms = Vec::new();
    let mut all_undelivered = Vec::new();
    for i in order {
        let entry = &entries[i];
        let dir_path = entry.json["dir"].clone();
        for alarm in entry.json["alarms"].as_array().into_iter().flatten() {
            let mut item = alarm.clone();
            if let Some(obj) = item.as_object_mut() {
                obj.insert("dir".to_string(), dir_path.clone());
            }
            all_alarms.push(item);
        }
        all_undelivered.extend(entry.top_held.iter().cloned());
    }
    if scanned.unsupported_count > 0 {
        let formats: Vec<String> = scanned
            .unsupported_formats
            .iter()
            .copied()
            .map(super::store::format_label)
            .collect();
        all_alarms.push(json!({
            "kind": "unsupported_format",
            "text": format!(
                "{} 个状态文件格式不受支持（文件格式 {}，当前只接受格式 {}），已保留原文件，不会自动清空或重建",
                scanned.unsupported_count,
                formats.join("、"),
                state::FORMAT
            ),
            "since": scanned.unsupported_since.unwrap_or(read_at),
        }));
    }
    if scanned.corrupt > 0 {
        all_alarms.push(json!({
            "kind": "corrupt_state",
            "text": format!("{} 个状态文件损坏，下次 hook 会自动重建", scanned.corrupt),
            "since": scanned.corrupt_since.unwrap_or(read_at),
        }));
    }
    let dirs: Vec<Value> = entries.into_iter().map(|e| e.json).collect();
    json!({"ok": true, "installed": installed, "registration": registration.to_json(), "dirs": dirs, "alarms": all_alarms, "held": all_undelivered})
}

struct ScannedStates {
    states: Vec<DirState>,
    corrupt: usize,
    corrupt_since: Option<u64>,
    unsupported_count: usize,
    unsupported_formats: BTreeSet<Option<u64>>,
    unsupported_since: Option<u64>,
}

fn scan_states(data: &Path) -> ScannedStates {
    // Read-only: event updates (`main`, conflicts, finished landings, queue
    // alarms) are already persisted by `on-event` and hooks, so `status` never
    // spawns per-directory refreshes. Uses the single `scan_all` read path:
    // concurrent removals are skipped, non-current formats are surfaced under
    // `unsupported_format` (preserved untouched), unparseable or unreadable
    // files count as corrupt, and deleted directories are omitted (their
    // unlanded work belongs to kernel `aigit status`).
    let mut states = Vec::new();
    let mut corrupt = 0usize;
    let mut corrupt_since: Option<u64> = None;
    let mut unsupported_count = 0usize;
    let mut unsupported_formats = BTreeSet::new();
    let mut unsupported_since: Option<u64> = None;
    for entry in state::scan_all(data) {
        match entry.result {
            Ok(ReadResult::Ok(st)) => {
                if Path::new(&st.dir).is_dir() {
                    states.push(*st);
                }
            }
            Ok(ReadResult::Missing) => {}
            Ok(ReadResult::UnsupportedFormat { format, mtime, .. }) => {
                unsupported_count += 1;
                unsupported_formats.insert(format);
                if let Some(t) = mtime {
                    unsupported_since = Some(unsupported_since.map_or(t, |cur| cur.min(t)));
                }
            }
            Ok(ReadResult::Corrupt { mtime, .. }) => {
                corrupt += 1;
                if let Some(t) = mtime {
                    corrupt_since = Some(corrupt_since.map_or(t, |cur| cur.min(t)));
                }
            }
            Err(_) => corrupt += 1,
        }
    }
    states.sort_by(|a, b| a.dir.cmp(&b.dir));
    ScannedStates {
        states,
        corrupt,
        corrupt_since,
        unsupported_count,
        unsupported_formats,
        unsupported_since,
    }
}

/// Fetch live kernel [`LandingView`]s once via `aigit dirs --status --json`.
/// In `AIGIT_IN_PLUGIN_STATUS=1` fast mode, only queries the kernel when some
/// directory with an open change is ended, idle, has an env-fault entry, has a
/// dormant `caught-up` candidate, or has a pending landing-failure
/// note so active worktrees stay O(0) git subprocesses.
fn fetch_kernel_views(
    place: &Place,
    states: &[DirState],
    fast_plugin: bool,
    read_at: u64,
) -> Option<DirMap<LandingView>> {
    if states.is_empty() {
        return None;
    }
    if fast_plugin {
        let mut alarm_after: Option<u64> = None;
        let needs_check = states.iter().any(|s| {
            if landing::needs_status_view(s) {
                return true;
            }
            if s.repo.change.is_none() {
                return false;
            }
            if s.session.ended.is_some() || s.session.idle.is_idle() {
                return true;
            }
            let has_caught_up = s
                .inbox
                .notes
                .iter()
                .any(|w| !w.finished() && w.from == CORE && caught_up::is_key(&w.key));
            if !has_caught_up || hold::has_open_task(s, read_at) {
                return false;
            }
            let lim = *alarm_after.get_or_insert_with(|| Config::load_for(place).alarm_after);
            s.session.quiet_secs(read_at, lim).is_some()
        });
        if !needs_check {
            return None;
        }
    }
    center::command_json(&place.root, &["dirs", "--status"])
        .ok()
        .map(|resp| LandingView::from_dirs_status(&resp).0)
}

struct DirReport {
    json: Value,
    top_held: Vec<Value>,
}

struct Undelivered {
    /// Every pending note stored in this directory's state file (`dirs[].held`).
    all: Vec<Value>,
    /// Subset forwarded to top-level `held` (and thus `aigit status`): skips
    /// `caught-up` notes of dormant directories (ended session or idle without
    /// work) while keeping todos, `tell` notes, and active-dir `caught-up`.
    top: Vec<Value>,
}

/// Preserve the historical `owner` status field while routing uses `to`.
/// Accessor notes report the writer remembered for their paths, and a single
/// explicit recipient maps directly. This is display metadata only and never
/// changes who may receive a note.
fn legacy_owner(state: &DirState, note: &Note) -> Option<String> {
    if note.owner.is_some() {
        return note.owner.clone();
    }
    match &note.to {
        RecipientSpec::Ids { ids } if ids.len() == 1 => ids.first().cloned(),
        RecipientSpec::Accessor if !note.paths.is_empty() => {
            state.owner_of(&note.paths).or_else(|| {
                let mut owners: Vec<String> = state
                    .session
                    .last_files
                    .iter()
                    .filter(|(_, files)| {
                        files
                            .iter()
                            .any(|file| note.paths.iter().any(|path| path_matches(file, path)))
                    })
                    .map(|(agent, _)| agent.clone())
                    .collect();
                owners.sort();
                owners.dedup();
                owners.into_iter().next()
            })
        }
        _ => None,
    }
}

/// Undelivered notes, the core's and other plugins'. `owner` is retained as
/// legacy display metadata alongside the new `to` recipient description.
/// `reason` is `unconfirmed` while notes wait for their teller (told for
/// an older version or main, or being checked again; see `premise.rs`),
/// else `waiting`. Emitted under the fixed JSON key `"held"`.
fn undelivered(
    place: &Place,
    s: &DirState,
    view: Option<&LandingView>,
    publish_settled: bool,
    t: u64,
) -> Undelivered {
    if !s.inbox.notes.iter().any(|w| !w.finished()) {
        return Undelivered {
            all: Vec::new(),
            top: Vec::new(),
        };
    }
    let has_caught_up = s
        .inbox
        .notes
        .iter()
        .any(|w| !w.finished() && w.from == CORE && caught_up::is_key(&w.key));
    let dormant_caught_up = has_caught_up
        && (s.session.ended.is_some()
            || s.is_idle_without_work(view, t, || Config::load_for(place).alarm_after));
    let wait = if s.inbox.notes.iter().any(|w| s.awaits(w)) {
        Config::load_for(place).wait
    } else {
        Default::default()
    };
    let workdir = Path::new(&s.dir);
    let mut all = Vec::new();
    let mut top = Vec::new();
    for w in &s.inbox.notes {
        if w.finished()
            || landing::is_stale_landing_note(w, view)
            || landing::is_suppressed_by_main_conflict(s, w)
            || refresh::is_stale_publish_failed(w, publish_settled)
        {
            continue;
        }
        let mut pruned;
        let note = if w.prunes_missing_paths() && !w.paths.is_empty() {
            pruned = w.clone();
            if !pruned.prune_missing_paths(workdir, s.session.session_gen, t) || pruned.finished() {
                continue;
            }
            &pruned
        } else {
            w
        };
        let reason = if s.is_unconfirmed(note, wait, t) {
            "unconfirmed"
        } else {
            "waiting"
        };
        let item = json!({
            "dir": s.dir,
            "key": note.key,
            "todo": note.todo,
            "paths": note.paths,
            "text": note.text,
            "reason": reason,
            "since": note.since,
            "from": note.from,
            "owner": legacy_owner(s, note),
            "to": note.to,
            "version": note.version(),
            "main": note.main(),
            "checking": note.checking(),
            "sent": note.has_live_receipt(s.session.session_gen, t),
            "wake_unconfirmed": note.wake_unconfirmed,
        });
        if !(dormant_caught_up && w.from == CORE && caught_up::is_key(&w.key)) {
            top.push(item.clone());
        }
        all.push(item);
    }
    Undelivered { all, top }
}

fn dir_json(
    place: &Place,
    s: &DirState,
    view: Option<&LandingView>,
    publish_settled: bool,
    print: Option<&Footprint>,
    t: u64,
) -> DirReport {
    let undelivered_list = undelivered(place, s, view, publish_settled, t);
    let alarms: Vec<Value> = alarms::compute(s, view, publish_settled, t, || {
        Config::load_for(place).alarm_after
    })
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
    let rejected = view.and_then(landing::active_rejection).map(|e| {
        json!({
            "entry": e.entry,
            "version": e.version,
            "reason": landing::why_entry(e),
            "infra": e.is_infra(),
        })
    });
    let unconfirmed = landing::unconfirmed_status(s, view);
    let request_error = landing::request_error_status(s, view);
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
    DirReport {
        json: json!({
            "dir": s.dir,
            "session": s.session.id,
            "session_ended": s.session.ended,
            "last_hook": s.session.last_hook,
            "idle": s.session.idle.since(),
            "woken": woken,
            "held": undelivered_list.all,
            "alarms": alarms,
            "blocked": s.repo.blocked,
            "main_conflict": conflict,
            "landing": landing,
            "rejected": rejected,
            "unconfirmed": unconfirmed,
            "request_error": request_error,
            "recovered": s.recovered,
            "read": read,
            "read_error": read_error,
            "wrote": wrote,
            "wrote_error": wrote_error,
        }),
        top_held: undelivered_list.top,
    }
}

/// The same, for people.
pub fn text(value: &Value) -> String {
    let mut lines = Vec::new();
    if value["installed"] != true
        && let Some(reg) =
            aigit_plugin_kit::aigit::format_registration_from_json(&value["registration"])
    {
        lines.push(format!("aigit-agent：{reg}"));
    }
    let body_start = lines.len();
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
        if let Some(rej) = dir["rejected"].as_object() {
            let entry = rej.get("entry").and_then(Value::as_i64).unwrap_or(0);
            let reason = rej.get("reason").and_then(Value::as_str).unwrap_or("");
            lines.push(format!("  最近落地被拒（#{entry}）：{reason}"));
        }
        if let Some(version) = dir["unconfirmed"]["version"].as_str() {
            let reason = dir["unconfirmed"]["reason"].as_str().unwrap_or_default();
            lines.push(format!("  版本 {version} 的落地请求未确认，{reason}"));
        }
        if let Some(version) = dir["request_error"]["version"].as_str() {
            let error = &dir["request_error"];
            let code = error["code"].as_str().unwrap_or_default();
            let reason = error["reason"].as_str().unwrap_or_default();
            lines.push(format!(
                "  版本 {version} 的落地请求被拒（{code}），{reason}"
            ));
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
            let key = p["key"].as_str().unwrap_or("");
            let tag = if key.is_empty() {
                String::new()
            } else {
                format!(" [{key}]")
            };
            let paths: Vec<&str> = p["paths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let msg = p["text"].as_str().unwrap_or("");
            if paths.is_empty() {
                lines.push(format!("  {how}{tag}：{msg}"));
            } else {
                lines.push(format!("  {how}{tag}（{}）：{msg}", paths.join("、")));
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
    if lines.len() == body_start {
        lines.push("还没有 agent 在这个仓库里干过活".into());
    }
    lines.join("\n")
}
