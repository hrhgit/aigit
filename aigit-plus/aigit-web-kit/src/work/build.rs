//! 把请求、改动和落地对成一张表：机器、会话、每次请求。纯计算，不跑命令。

use super::Input;
use super::log::{Change, Landing};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// 总表里原话和回复各带多少个字符，全文另取。
const BRIEF: usize = 400;

/// 一个会话。`agent` 是 `宿主/会话号`，不知道是谁的改动归到空的那一个。
#[derive(Default)]
pub(super) struct Lane {
    pub(super) dir: Value,
    pub(super) title: Value,
    pub(super) turns: Vec<Value>,
    pub(super) changes: Vec<Value>,
    pub(super) cards: Vec<Value>,
}

pub(super) type Lanes = BTreeMap<(String, String), Lane>;

pub fn build(input: &Input) -> Value {
    let local = input.local_machine.unwrap_or_default();
    let mut lanes = Lanes::new();
    for t in list(&input.turns) {
        add_turn(&mut lanes, local, t);
    }
    let mut reporting = BTreeSet::new();
    for m in list(&input.reported) {
        let id = text(&m["machine"]);
        if input
            .local_machine
            .is_some_and(|local| m["local"].as_bool().unwrap_or(id == local))
        {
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
        add_change(&mut lanes, input, local, id, c);
    }
    for turn in lanes.values_mut().flat_map(|lane| &mut lane.turns) {
        if let Some(landings) = turn["landings"].as_array_mut() {
            landings.sort_by_key(|l| l["time"].as_i64());
        }
    }
    name_lanes(&mut lanes, input, local);
    add_cards(&mut lanes, input, local);
    let tasks = super::tasks::build(&lanes, input, local);
    let sessions: Vec<_> = lanes
        .into_iter()
        .map(|((machine, agent), lane)| {
            let (host, session) = agent.split_once('/').unwrap_or((&agent, ""));
            json!({
                "machine": machine, "agent": host, "session": session, "dir": lane.dir,
                "title": lane.title, "turns": lane.turns, "changes": lane.changes, "cards": lane.cards,
            })
        })
        .collect();
    json!({
        "ok": true, "time": input.now, "since": input.since, "repo": input.repo,
        "recording": input.turns.is_some(),
        "has_overview": input.local_machine.is_some(),
        "has_conflicts": input.local_machine.is_some(),
        "machines": machines(input, local, &reporting),
        "sessions": sessions,
        "tasks": tasks,
        "decisions": input.decisions,
        "errors": input.errors,
    })
}

fn add_cards(lanes: &mut Lanes, input: &Input, local: &str) {
    for card in &input.cards {
        if card["auto"] != false || !card["start"].is_i64() {
            continue;
        }
        let machine = card["machine"].as_str().unwrap_or(local);
        let key = (machine.to_owned(), text(&card["agent"]).to_owned());
        let lane = if !key.1.is_empty() && lanes.contains_key(&key) {
            lanes.get_mut(&key)
        } else {
            let mut matches = lanes.iter_mut().filter(|((id, agent), lane)| {
                id == machine
                    && !agent.is_empty()
                    && lane.dir.is_string()
                    && lane.dir == card["dir"]
            });
            let first = matches.next();
            if matches.next().is_some() {
                continue;
            }
            first.map(|(_, lane)| lane)
        };
        if let Some(lane) = lane {
            let mut row = card.clone();
            if let Some(fields) = row.as_object_mut() {
                for key in ["machine", "requests", "reply", "turns_available"] {
                    fields.remove(key);
                }
            }
            if let Some(files) = row["actual"].as_array_mut() {
                files.truncate(100)
            }
            clip_card(&mut row);
            lane.cards.push(row);
        }
    }
    for lane in lanes.values_mut() {
        lane.cards.sort_by_key(|card| card["start"].as_i64());
    }
}

pub(super) fn clip_card(value: &mut Value) {
    match value {
        Value::String(s) => {
            if let Some((end, _)) = s.char_indices().nth(1000) {
                s.truncate(end)
            }
        }
        Value::Array(a) => a.iter_mut().for_each(clip_card),
        Value::Object(o) => o.values_mut().for_each(clip_card),
        _ => {}
    }
}

fn list(v: &Option<Value>) -> impl Iterator<Item = &Value> {
    v.as_ref().and_then(Value::as_array).into_iter().flatten()
}

pub(super) fn text(v: &Value) -> &str {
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

pub(super) fn landing(input: &Input, l: &Landing, c: &Change) -> Value {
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
    let named = &input.machine_names;
    let mut rows: Vec<Value> = input
        .machines
        .iter()
        .filter(|m| m["forgotten"] != true)
        .map(|m| {
            let main = (
                text(&m["main"]).to_owned(),
                input.shared.unwrap_or_default().to_owned(),
            );
            let here = input
                .local_machine
                .is_some_and(|id| m["self"].as_bool().unwrap_or(m["machine"] == id));
            let far = input.distance.get(&main).unwrap_or(&Value::Null);
            json!({
                "machine": m["machine"], "name": m["name"], "local": here,
                "site": m["site"], "written": m["written"], "main": m["main"],
                "ahead": far["ahead"], "behind": far["behind"],
                "turns": here || reporting.contains(text(&m["machine"])),
            })
        })
        .collect();
    if input.local_machine.is_some() && !rows.iter().any(|m| m["local"] == true) {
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
