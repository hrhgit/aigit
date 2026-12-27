//! 把请求、改动和落地对成一张表：机器、会话、每次请求。纯计算，不跑命令。

use super::Input;
use super::log::{Change, Landing};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// 总表里原话和回复各带多少个字符，全文另取。
const BRIEF: usize = 400;

/// 一个会话。`agent` 是 `宿主/会话号`，不知道是谁的改动归到空的那一个。
#[derive(Default)]
struct Lane {
    dir: Value,
    title: Value,
    turns: Vec<Value>,
    changes: Vec<Value>,
}

type Lanes = BTreeMap<(String, String), Lane>;

pub(super) fn build(input: &Input) -> Value {
    let local = input.raw.machine.clone().unwrap_or_default();
    let mut lanes = Lanes::new();
    for t in list(&input.turns) {
        add_turn(&mut lanes, &local, t);
    }
    let mut reporting = BTreeSet::new();
    for m in list(&input.reported) {
        let id = text(&m["machine"]);
        if m["local"] == true {
            continue;
        }
        if !m["turns"].is_null() {
            reporting.insert(id.to_owned());
        }
        for t in m["turns"].as_array().into_iter().flatten() {
            if t["end"].as_i64().is_none_or(|end| end >= input.since) {
                add_turn(&mut lanes, id, t);
            }
        }
    }
    for lane in lanes.values_mut() {
        lane.turns.sort_by_key(|t| t["start"].as_i64());
    }
    for (id, c) in &input.changes.all {
        add_change(&mut lanes, input, &local, id, c);
    }
    name_lanes(&mut lanes, input, &local);
    let sessions: Vec<_> = lanes
        .into_iter()
        .map(|((machine, agent), lane)| {
            let (host, session) = agent.split_once('/').unwrap_or((&agent, ""));
            json!({
                "machine": machine, "agent": host, "session": session, "dir": lane.dir,
                "title": lane.title, "turns": lane.turns, "changes": lane.changes,
            })
        })
        .collect();
    let mut errors = input.errors.clone();
    errors.extend(
        input.state["errors"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
    );
    json!({
        "ok": true, "time": input.now, "since": input.since, "repo": input.state["repo"],
        "recording": input.turns.is_some(),
        "machines": machines(input, &local, &reporting),
        "sessions": sessions,
        "decisions": input.state["decisions"],
        "errors": errors,
    })
}

fn list(v: &Option<Value>) -> impl Iterator<Item = &Value> {
    v.as_ref().and_then(Value::as_array).into_iter().flatten()
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

fn address(row: &Value) -> String {
    format!("{}/{}", text(&row["agent"]), text(&row["session"]))
}

fn add_turn(lanes: &mut Lanes, machine: &str, t: &Value) {
    let lane = lanes.entry((machine.to_owned(), address(t))).or_default();
    if !t["dir"].is_null() {
        lane.dir = t["dir"].clone();
    }
    let brief = |key: &str| match t[key].as_str() {
        Some(s) => json!(s.chars().take(BRIEF).collect::<String>()),
        None => Value::Null,
    };
    lane.turns.push(json!({
        "start": t["start"], "end": t["end"], "state": t["state"], "last_seen": t["last_seen"],
        "text": brief("text"), "reply": brief("reply"), "landings": [],
    }));
}

/// 时间 `at` 落在哪次请求里：开始得最晚、又不晚于它的那次。
fn turn_at(lane: &Lane, at: i64) -> Option<usize> {
    let started = |t: &Value| t["start"].as_i64().is_some_and(|s| s <= at);
    lane.turns.iter().rposition(started)
}

fn add_change(lanes: &mut Lanes, input: &Input, local: &str, id: &str, c: &Change) {
    let machine = c.machine.as_deref().unwrap_or(local);
    let mut loose = vec![];
    for l in &c.landings {
        let row = landing(input, l, c);
        let key = (machine.to_owned(), l.agent.clone().unwrap_or_default());
        let lane = lanes.get_mut(&key);
        match lane.and_then(|lane| turn_at(lane, l.made).map(|i| (lane, i))) {
            Some((lane, i)) => {
                if let Some(landings) = lane.turns[i]["landings"].as_array_mut() {
                    landings.push(row);
                }
            }
            None => loose.push(row),
        }
    }
    // 落地全都对上了请求、自己也结束了的改动，没有别的可说。
    if !c.open && loose.is_empty() && !c.landings.is_empty() {
        return;
    }
    let key = (machine.to_owned(), c.agent.clone().unwrap_or_default());
    let lane = lanes.entry(key).or_default();
    let made = c.versions.values().copied().max().unwrap_or(c.start);
    let turn = turn_at(lane, made).map(|i| lane.turns[i]["start"].clone());
    lane.changes.push(json!({
        "change": id, "title": c.title, "start": c.start, "end": c.last, "open": c.open,
        "conflict": c.conflict, "landings": loose, "turn": turn,
    }));
}

fn landing(input: &Input, l: &Landing, c: &Change) -> Value {
    let commit = input.commits.get(&l.commit);
    let shared = input
        .unshared
        .as_ref()
        .map(|list| !list.contains(&l.commit));
    json!({
        "commit": l.commit, "time": l.time, "subject": commit["subject"], "files": commit["files"],
        "files_total": commit["files_total"], "shared": shared,
        "conflicts": c.conflicts, "rejected": c.rejected,
    })
}

/// 标题：本机的问宿主，别的机器的看它报来的名单。
fn name_lanes(lanes: &mut Lanes, input: &Input, local: &str) {
    let mut name = |machine: &str, rows: &Value| {
        for row in rows.as_array().into_iter().flatten() {
            if let Some(lane) = lanes.get_mut(&(machine.to_owned(), address(row))) {
                if lane.title.is_null() {
                    lane.title = row["title"].clone();
                }
                if lane.dir.is_null() {
                    lane.dir = row["dir"].clone();
                }
            }
        }
    };
    name(local, &input.titles);
    for m in list(&input.reported) {
        name(text(&m["machine"]), &m["sessions"]);
    }
}

fn machines(input: &Input, local: &str, reporting: &BTreeSet<String>) -> Vec<Value> {
    let known = input.state["machines"].as_array().into_iter().flatten();
    let named: BTreeMap<_, _> = known.map(|m| (text(&m["machine"]), &m["name"])).collect();
    let sync = match input.raw.plugins.get("multi") {
        Some(crate::fetch::PluginState::Ok(v)) => v,
        _ => &Value::Null,
    };
    let mut rows: Vec<Value> = sync["machines"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["forgotten"] != true)
        .map(|m| {
            let main = (
                text(&m["main"]).to_owned(),
                text(&sync["trunk"]["shared"]).to_owned(),
            );
            let far = input.distance.get(&main).unwrap_or(&Value::Null);
            json!({
                "machine": m["machine"], "name": m["name"], "local": m["self"] == true,
                "site": m["site"], "written": m["written"], "main": m["main"],
                "ahead": far["ahead"], "behind": far["behind"],
                "turns": m["self"] == true || reporting.contains(text(&m["machine"])),
            })
        })
        .collect();
    if !rows.iter().any(|m| m["local"] == true) {
        rows.push(json!({
            "machine": local, "name": named.get(local), "local": true, "site": null,
            "written": null, "main": null, "ahead": null, "behind": null, "turns": true,
        }));
    }
    let listed: BTreeSet<String> = rows
        .iter()
        .map(|m| text(&m["machine"]).to_owned())
        .collect();
    for id in input
        .changes
        .all
        .values()
        .filter_map(|c| c.machine.as_ref())
    {
        if !listed.contains(id) && !rows.iter().any(|m| m["machine"] == id.as_str()) {
            rows.push(json!({
                "machine": id, "name": named.get(id.as_str()), "local": false, "site": null,
                "written": null, "main": null, "ahead": null, "behind": null,
                "turns": reporting.contains(id),
            }));
        }
    }
    let sessions = |id: &Value| {
        let found = list(&input.reported).find(|m| m["machine"] == *id)?;
        Some(json!({"at": found["sessions_at"], "count": found["sessions"].as_array()?.len()}))
    };
    for m in &mut rows {
        m["sessions"] = sessions(&m["machine"]).unwrap_or(Value::Null);
    }
    rows.sort_by_key(|m| m["local"] != true);
    rows
}

#[cfg(test)]
mod tests;
