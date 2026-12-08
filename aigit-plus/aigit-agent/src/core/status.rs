//! `aigit agent status`: for each work directory, what waits to be handed
//! to its agent, the alarms, and how many landing moments a conflict with
//! main has cost it. Alarms that depend on time or on the session are
//! worked out when asked. Each directory also lists the paths its session
//! read and its change wrote (`footprint.rs`); `--path` keeps only the
//! directories that read or wrote the given paths.

use super::config::Config;
use super::deliver::refresh_stirred;
use super::footprint::{self, Footprint};
use super::place::Place;
use super::run::now;
use super::state::{self, DirState};
use super::tell::failure;
use super::words;
use serde_json::{Value, json};
use std::path::Path;

pub fn status(cwd: &Path, args: &[String]) -> Value {
    let Some(place) = Place::locate_repo(cwd) else {
        return failure("not_aigit", "这里不是用着 aigit 的仓库");
    };
    let wanted = match footprint::wanted(&place, args) {
        Ok(wanted) => wanted,
        Err(e) => return failure("usage", e),
    };
    let config = Config::load(&place.root);
    let data = place.data();
    // Directories the event reader marked: work out what waits there from how
    // they are now on an in-memory copy so `status` stays read-only and leaves
    // `stirred` intact for the next hook (which also updates `state.head`).
    // Refresh in parallel when several dirs are stirred so `aigit status` stays
    // well within its plugin status timeout.
    let mut states = state::all(&data);
    let stirred_count = states
        .iter()
        .filter(|s| s.stirred.is_some() && Path::new(&s.dir).is_dir())
        .count();
    if stirred_count > 1 {
        std::thread::scope(|scope| {
            for s in &mut states {
                if s.stirred.is_some() && Path::new(&s.dir).is_dir() {
                    scope.spawn(move || {
                        refresh_stirred(s);
                    });
                }
            }
        });
    } else {
        for s in &mut states {
            if s.stirred.is_some() && Path::new(&s.dir).is_dir() {
                refresh_stirred(s);
            }
        }
    }
    let prints = footprint::of_all(&place, &states);
    let dirs: Vec<Value> = states
        .iter()
        .zip(&prints)
        .filter(|(_, f)| wanted.is_empty() || f.touches(&wanted))
        .map(|(s, f)| dir_json(s, f, &config))
        .collect();
    let mut all_alarms = Vec::new();
    let mut all_held = Vec::new();
    for dir in &dirs {
        let dir_path = dir["dir"].clone();
        for alarm in dir["alarms"].as_array().into_iter().flatten() {
            let mut item = alarm.clone();
            if let Some(obj) = item.as_object_mut() {
                obj.insert("dir".to_string(), dir_path.clone());
            }
            all_alarms.push(item);
        }
        for h in dir["held"].as_array().into_iter().flatten() {
            all_held.push(h.clone());
        }
    }
    json!({"ok": true, "dirs": dirs, "alarms": all_alarms, "held": all_held})
}

/// Words not done yet, the core's and other plugins', with whose they are
/// (`owner`: `null` nobody's yet, `""` the main agent, else a subagent).
/// `reason` is `unconfirmed` while words wait for their teller (told for
/// an older version or main, or being checked again; see `premise.rs`),
/// else `waiting`.
fn held(s: &DirState, config: &Config) -> Vec<Value> {
    let (t, wait) = (now(), config.wait);
    // Asking notes when a wait starts: on a copy, nothing is written.
    let mut probe = s.clone();
    (0..s.words.len())
        .filter(|&i| !s.words[i].done())
        .map(|i| {
            let w = &s.words[i];
            let unconfirmed = probe.unconfirmed(i, wait, t);
            let reason = if unconfirmed {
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
                "version": w.version,
                "main": w.main,
                "checking": w.checking,
            })
        })
        .collect()
}

/// Alarms kept in the state, and those that hold now.
fn alarms(s: &DirState, held: &[Value], config: &Config) -> Vec<Value> {
    let mut out: Vec<Value> = s
        .alarms
        .iter()
        .map(|a| json!({"kind": a.kind, "text": a.text, "since": a.since}))
        .collect();
    let unfinished = held.iter().any(|p| p["todo"] == true)
        || !s.batch.is_empty()
        || !s.requests.is_empty()
        || s.main_conflict.is_some();
    if let Some(ended) = s.session_ended
        && unfinished
    {
        out.push(
            json!({"kind": "session_ended", "text": words::ALARM_SESSION_ENDED, "since": ended}),
        );
    }
    // Notes wait for the agent to come near their files, however long:
    // only todos count. Deleted worktrees cannot be refreshed, so ignore any
    // stale `stirred` stamp on missing dirs rather than emitting phantom alarms.
    let dir_stirred = Path::new(&s.dir).is_dir().then_some(s.stirred).flatten();
    let oldest = held
        .iter()
        .filter(|p| p["todo"] == true)
        .filter_map(|p| p["since"].as_u64())
        .chain(dir_stirred)
        .min();
    let t = now();
    if let Some(since) = oldest
        && t.saturating_sub(since) >= config.alarm_after
        && t.saturating_sub(s.last_hook) >= config.alarm_after
    {
        let text = words::alarm_waiting(t - since);
        out.push(json!({"kind": "waiting", "text": text, "since": since}));
    }
    out
}

fn dir_json(s: &DirState, print: &Footprint, config: &Config) -> Value {
    let held = held(s, config);
    let alarms = alarms(s, &held, config);
    let conflict = s
        .main_conflict
        .as_ref()
        .map(|c| json!({"paths": c.paths, "count": c.count, "since": c.since}));
    let landing: Vec<Value> = s
        .requests
        .iter()
        .map(|r| json!({"entry": r.entry, "version": r.version, "signal": r.signal, "at": r.at}))
        .collect();
    let woken = s
        .woken
        .as_ref()
        .map(|w| json!({"at": w.at, "ok": w.ok, "why": w.why}));
    json!({
        "dir": s.dir,
        "session": s.session,
        "session_ended": s.session_ended,
        "last_hook": s.last_hook,
        "idle": s.idle,
        "woken": woken,
        "held": held,
        "alarms": alarms,
        "blocked": s.blocked,
        "main_conflict": conflict,
        "landing": landing,
        "recovered": s.recovered,
        "read": print.read.as_ref().ok(),
        "read_error": print.read.as_ref().err(),
        "wrote": print.wrote.as_ref().ok(),
        "wrote_error": print.wrote.as_ref().err(),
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
    if lines.is_empty() {
        "还没有 agent 在这个仓库里干过活".into()
    } else {
        lines.join("\n")
    }
}
