//! `aigit agent status`: for each work directory, what waits to be handed
//! to its agent, the alarms, and how many landing moments a conflict with
//! main has cost it. Alarms that depend on time or on the session are
//! worked out when asked. Each directory also lists the paths its session
//! read and its change wrote (`footprint.rs`). `--summary` skips these
//! lists. `--path` keeps only directories that read or wrote the given paths.

mod hooks;

use super::alarms;
use super::caught_up;
use super::config::Config;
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
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

/// The generic `aigit status` hook needs the same report as `--summary`.
const IN_PLUGIN_STATUS: &str = "AIGIT_IN_PLUGIN_STATUS";

enum Query {
    Live,
    Summary,
    Full(Vec<String>),
}

fn status_args(place: &Place, args: &[String]) -> Result<Query, String> {
    let mut live = false;
    let mut summary = false;
    let mut wanted = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let path = match arg.as_str() {
            "--json" => continue,
            "--live" => {
                live = true;
                continue;
            }
            "--summary" => {
                summary = true;
                continue;
            }
            "--path" => args.next().ok_or("--path 后面要给路径")?.as_str(),
            arg => arg
                .strip_prefix("--path=")
                .ok_or_else(|| format!("不认识的参数：{arg}"))?,
        };
        wanted.push(footprint::relative_path(place, path)?);
    }
    match (live, summary, wanted.is_empty()) {
        (true, false, true) => Ok(Query::Live),
        (false, true, true) => Ok(Query::Summary),
        (false, false, _) => Ok(Query::Full(wanted)),
        _ => Err("--live、--summary 和 --path 请选择一个".into()),
    }
}

/// Same current session as the top-level fields of each status row. Reading
/// an address needs no landing, alarm, hook or pending-delivery checks.
fn live(data: &Path) -> Value {
    let dirs: Vec<_> = scan_states(data)
        .states
        .into_iter()
        .filter(|s| s.session.ended.is_none())
        .filter_map(|s| {
            Some(json!({
                "dir": s.dir,
                "agent": s.session.host.as_deref()?,
                "session": s.session.id.as_deref()?,
                "idle": s.session.idle.since(),
            }))
        })
        .collect();
    json!({"ok": true, "live": true, "dirs": dirs})
}

pub fn status(cwd: &Path, args: &[String]) -> Value {
    let Some(place) = Place::locate_repo(cwd) else {
        return failure("not_aigit", "这里不是用着 aigit 的仓库");
    };
    let (summary, wanted) = match status_args(&place, args) {
        Ok(Query::Live) => return live(&place.data()),
        Ok(Query::Summary) => (true, Vec::new()),
        Ok(Query::Full(wanted)) => (false, wanted),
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
    let summary = summary || (wanted.is_empty() && std::env::var_os(IN_PLUGIN_STATUS).is_some());
    let dir_status = fetch_dir_status(&place, &states, summary, read_at);
    let views = dir_status
        .as_ref()
        .map(|v| LandingView::from_dirs_status(v).0);
    let view_of = |s: &DirState| views.as_ref().and_then(|m| m.get(Path::new(&s.dir)));
    let settled_of = |s: &DirState| {
        s.has_publish_failed() && refresh::probe_dir_publish_settled(Path::new(&s.dir))
    };
    let mut entries: Vec<DirReport> = if summary {
        states
            .iter()
            .map(|s| dir_json(&place, s, view_of(s), settled_of(s), None, read_at))
            .collect()
    } else {
        let prints = footprint::of_all(&place, &states, dir_status.as_ref());
        states
            .iter()
            .zip(&prints)
            .filter(|(_, f)| wanted.is_empty() || f.touches(&wanted))
            .map(|(s, f)| dir_json(&place, s, view_of(s), settled_of(s), Some(f), read_at))
            .collect()
    };
    let mut all_alarms = Vec::new();
    if installed
        && wanted.is_empty()
        && let Err(error) =
            hooks::append(&place, &states, dir_status.as_ref(), &mut entries, read_at)
    {
        all_alarms.push(json!({"kind":"hook_check_unknown", "since":read_at,
            "text":format!("无法核对 Codex 会话的 hook：{error}，请运行 aigit setup --check --host codex")}));
    }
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
        all_alarms.insert(0, json!({
            "kind": "unsupported_format",
            "repair": "install",
            "dirs": scanned.unsupported_dirs,
            "text": format!(
                "{} 个状态文件格式不受支持（文件格式 {}，当前只接受格式 {}）。已保留原文件。受影响的目录：{}。运行 aigit setup --repair 移开旧状态并恢复会话处理，工具结束和回合结束仍会尝试记版本",
                scanned.unsupported_count,
                formats.join("、"),
                state::FORMAT,
                scanned.unsupported_dirs.join("、")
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
    unsupported_dirs: Vec<String>,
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
    let mut unsupported_dirs = Vec::new();
    let mut unsupported_since: Option<u64> = None;
    for entry in state::scan_all(data) {
        match entry.result {
            Ok(ReadResult::Ok(st)) => {
                if Path::new(&st.dir).is_dir() {
                    states.push(*st);
                }
            }
            Ok(ReadResult::Missing) => {}
            Ok(ReadResult::UnsupportedFormat {
                format, mtime, dir, ..
            }) => {
                unsupported_count += 1;
                unsupported_dirs.push(dir.unwrap_or_else(|| entry.path.display().to_string()));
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
        unsupported_dirs,
        unsupported_since,
    }
}

/// Fetch live kernel [`LandingView`]s once via `aigit dirs --status --json`.
/// In summary mode, only queries the kernel when some
/// directory with an open change is ended, idle, has an env-fault entry, has a
/// dormant `caught-up` candidate, or has a pending landing-failure
/// note so active worktrees stay O(0) git subprocesses.
fn fetch_dir_status(
    place: &Place,
    states: &[DirState],
    summary: bool,
    read_at: u64,
) -> Option<Value> {
    if states.is_empty() {
        return None;
    }
    if summary {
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
            if !caught_up::has_unfinished(s) || hold::has_open_task(s, read_at) {
                return false;
            }
            let lim = *alarm_after.get_or_insert_with(|| Config::load_for(place).alarm_after);
            s.session.quiet_secs(read_at, lim).is_some()
        });
        if !needs_check {
            return None;
        }
    }
    center::command_json(&place.root, &["dirs", "--status"]).ok()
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

/// Undelivered notes, the core's and other plugins'.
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
    let dormant_caught_up = caught_up::has_unfinished(s)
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
        if w.access.is_some() || !w.is_current_for_status(&s.repo, view, publish_settled) {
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
            "to": note.to,
            "version": note.version(),
            "main": note.main(),
            "checking": note.checking(),
            "sent": note.has_live_receipt(s.session.session_gen, t),
            "wake_unconfirmed": note.wake_unconfirmed,
        });
        if !(dormant_caught_up && caught_up::is_note(w)) {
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
        .filter(|e| e.is_active_landing())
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
    let unverified = landing::unverified_status(s, view);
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
            "agent": s.session.host,
            "session": s.session.id,
            "sessions": s.session.roots().filter(|root| root.id.is_some()).map(|root| json!({"agent":root.host,"session":root.id,"session_ended":root.ended,"last_hook":root.last_hook,"idle":root.idle.since(),"woken":root.woken})).collect::<Vec<_>>(),
            "session_ended": s.session.ended,
            "last_hook": s.session.last_hook,
            "idle": s.session.idle.since(),
            "idle_confirmed": s.session.idle.is_idle() && !s.session.idle.is_unconfirmed(),
            "woken": woken,
            "held": undelivered_list.all,
            "alarms": alarms,
            "blocked": s.repo.blocked,
            "main_conflict": conflict,
            "landing": landing,
            "rejected": rejected,
            "unconfirmed": unconfirmed,
            "request_error": request_error,
            "unverified": unverified,
            "recovered": s.recovered,
            "read": read,
            "read_error": read_error,
            "wrote": wrote,
            "wrote_error": wrote_error,
        }),
        top_held: undelivered_list.top,
    }
}

fn live_text(value: &Value) -> String {
    let mut lines = Vec::new();
    for dir in value["dirs"].as_array().into_iter().flatten() {
        let state = if dir["idle"].is_null() {
            "忙碌"
        } else {
            "空闲"
        };
        lines.push(format!(
            "{}/{}  {state}  {}",
            dir["agent"].as_str().unwrap_or_default(),
            dir["session"].as_str().unwrap_or_default(),
            dir["dir"].as_str().unwrap_or_default()
        ));
    }
    if lines.is_empty() {
        return "当前没有在线会话".into();
    }
    lines.join("\n")
}

/// The same, for people.
pub fn text(value: &Value) -> String {
    if value["live"] == true {
        return live_text(value);
    }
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
        if let Some(unverified) = dir["unverified"].as_array().filter(|list| !list.is_empty()) {
            let map: std::collections::BTreeMap<String, String> = unverified
                .iter()
                .filter_map(|item| {
                    Some((
                        item["scope"].as_str()?.to_string(),
                        item["main_commit"].as_str()?.to_string(),
                    ))
                })
                .collect();
            if let Some(line) = super::texts::unverified_line(&map) {
                lines.push(format!("  {line}"));
            }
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
