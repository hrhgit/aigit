//! `aigit agent status`: for each work directory, what waits to be handed
//! to its agent, the alarms, and how many landing moments a conflict with
//! main has cost it. Alarms that depend on time or on the session are
//! worked out when asked.

use super::config::Config;
use super::deliver::refresh;
use super::look::Look;
use super::place::Place;
use super::run::{Aigit, now};
use super::state::{self, DirState};
use super::tell::failure;
use super::words;
use serde_json::{Value, json};
use std::path::Path;

pub fn status(cwd: &Path) -> Value {
    let Some(place) = Place::locate(cwd) else {
        return failure("not_aigit", "这里不是用着 aigit 的仓库");
    };
    let config = Config::load(&place.root);
    let data = place.data();
    // Directories the event reader marked: what waits there is worked out
    // from how they are now, as a hook would.
    for found in state::all(&data) {
        if found.stirred.is_none() || !Path::new(&found.dir).is_dir() {
            continue;
        }
        let Ok(mut locked) = state::lock(&data, &found.dir) else {
            continue;
        };
        let aigit = Aigit::new(Path::new(&found.dir));
        if let Some(dir_place) = Place::locate(Path::new(&found.dir))
            && let Ok(out) = aigit.status()
        {
            refresh(&mut locked.state, &dir_place, &aigit, &Look::from(&out));
            let _ = locked.save(false);
        }
    }
    let dirs: Vec<Value> = state::all(&data)
        .iter()
        .map(|s| dir_json(s, &config))
        .collect();
    json!({"ok": true, "dirs": dirs})
}

fn pending(s: &DirState) -> Vec<Value> {
    let said = s.said.iter().map(|m| {
        json!({"key": m.key, "interrupt": m.interrupt, "text": m.text, "since": m.since, "from": "aigit-agent"})
    });
    let notes = s.waiting_notes().map(|(key, n)| {
        json!({"key": key, "interrupt": n.interrupt, "text": n.text, "since": n.since, "from": "tell"})
    });
    said.chain(notes).collect()
}

/// Alarms kept in the state, and those that hold now.
fn alarms(s: &DirState, pending: &[Value], config: &Config) -> Vec<Value> {
    let mut out: Vec<Value> = s
        .alarms
        .iter()
        .map(|a| json!({"kind": a.kind, "text": a.text, "since": a.since}))
        .collect();
    let unfinished = pending.iter().any(|p| p["interrupt"] == true)
        || !s.batch.is_empty()
        || !s.requests.is_empty()
        || s.main_conflict.is_some();
    if let Some(ended) = s.session_ended
        && unfinished
    {
        out.push(
            json!({"kind": "session_ended", "text": words::alarm_session_ended(), "since": ended}),
        );
    }
    let oldest = pending
        .iter()
        .filter_map(|p| p["since"].as_u64())
        .chain(s.stirred)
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

fn dir_json(s: &DirState, config: &Config) -> Value {
    let pending = pending(s);
    let alarms = alarms(s, &pending, config);
    let conflict = s
        .main_conflict
        .as_ref()
        .map(|c| json!({"paths": c.paths, "count": c.count, "since": c.since}));
    let landing: Vec<Value> = s
        .requests
        .iter()
        .map(|r| json!({"entry": r.entry, "version": r.version, "signal": r.signal, "at": r.at}))
        .collect();
    json!({
        "dir": s.dir,
        "session": s.session,
        "session_ended": s.session_ended,
        "last_hook": s.last_hook,
        "pending": pending,
        "alarms": alarms,
        "blocked": s.blocked,
        "main_conflict": conflict,
        "landing": landing,
        "recovered": s.recovered,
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
            dir["pending"].as_array().map_or(0, Vec::len)
        ));
        for alarm in dir["alarms"].as_array().into_iter().flatten() {
            lines.push(format!("  警报：{}", alarm["text"].as_str().unwrap_or("")));
        }
        for p in dir["pending"].as_array().into_iter().flatten() {
            let how = if p["interrupt"] == true {
                "插话"
            } else {
                "夹带"
            };
            lines.push(format!("  {how}：{}", p["text"].as_str().unwrap_or("")));
        }
    }
    if lines.is_empty() {
        "还没有 agent 在这个仓库里干过活".into()
    } else {
        lines.join("\n")
    }
}
