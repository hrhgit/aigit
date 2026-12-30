//! 把仓库里的任务卡（含自动卡、排队中与跨机卡）整理成以“仓库任务”为主轴的列表，
//! 关联各次请求、落地提交、进行中改动及影响到的目录与文件。

use super::Input;
use super::build::{Lanes, clip_card, landing, text};
use super::log::Change;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const MAX_ACTUAL: usize = 200;

struct CardItem<'a> {
    card: &'a Value,
    id: String,
    machine: String,
    lane: Option<(String, String)>,
    start: i64,
    end: Option<i64>,
}

pub(super) fn build(lanes: &Lanes, input: &Input, local: &str) -> Vec<Value> {
    let mut commit_landings: HashMap<&str, Value> = HashMap::new();
    for c in input.changes.all.values() {
        for l in &c.landings {
            commit_landings
                .entry(l.commit.as_str())
                .or_insert_with(|| landing(input, l, c));
        }
    }

    let mut items = collect_cards(lanes, input, local);
    // 同一个 lane 里的卡按开始时间升序，用来把每次请求唯一归属到开始最晚且覆盖它的卡。
    let mut by_lane: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (idx, item) in items.iter().enumerate() {
        if let Some(key) = &item.lane {
            by_lane.entry(key.clone()).or_default().push(idx);
        }
    }
    for indices in by_lane.values_mut() {
        indices.sort_by(|&a, &b| {
            items[a]
                .start
                .cmp(&items[b].start)
                .then_with(|| items[a].id.cmp(&items[b].id))
        });
    }

    let mut card_turns: Vec<Vec<Value>> = vec![Vec::new(); items.len()];
    let mut claimed_turns: HashSet<((String, String), i64, usize)> = HashSet::new();
    for (key, indices) in &by_lane {
        let Some(lane) = lanes.get(key) else { continue };
        for (ti, turn) in lane.turns.iter().enumerate() {
            let Some(t_start) = turn["start"].as_i64() else {
                continue;
            };
            let t_stop = turn_stop(turn, lane.turns.get(ti + 1), input.now);
            let owner = indices.iter().copied().rfind(|&idx| {
                items[idx].start <= t_stop && items[idx].end.is_none_or(|e| e >= t_start)
            });
            if let Some(idx) = owner {
                card_turns[idx].push(turn.clone());
                claimed_turns.insert((key.clone(), t_start, ti));
            }
        }
    }

    let mut tasks = Vec::new();
    let mut claimed_changes: HashSet<String> = HashSet::new();
    let mut claimed_commits: HashSet<String> = HashSet::new();

    for (idx, item) in items.drain(..).enumerate() {
        let turns = std::mem::take(&mut card_turns[idx]);
        let task = build_card_task(
            &item,
            turns,
            lanes,
            input,
            &commit_landings,
            &mut claimed_changes,
            &mut claimed_commits,
        );
        tasks.push(task);
    }

    // 兜底：存在有实际改动或落地却未被任何卡认领的改动（例如裸站点上的旧机器），
    // 只为有实际改动的记录生成自动兜底任务，纯问答不进入任务列表。
    let mut fallback = build_unclaimed_changes(
        lanes,
        input,
        local,
        &claimed_changes,
        &claimed_commits,
        &claimed_turns,
    );
    tasks.append(&mut fallback);

    tasks.sort_by(|a, b| {
        let active =
            |v: &Value| matches!(v["state"].as_str(), Some("active" | "waiting" | "paused"));
        active(b)
            .cmp(&active(a))
            .then_with(|| b["last"].as_i64().cmp(&a["last"].as_i64()))
            .then_with(|| b["start"].as_i64().cmp(&a["start"].as_i64()))
            .then_with(|| text(&a["id"]).cmp(text(&b["id"])))
    });
    tasks
}

fn collect_cards<'a>(lanes: &Lanes, input: &'a Input, local: &str) -> Vec<CardItem<'a>> {
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for card in input.cards {
        let id = text(&card["id"]);
        if id.is_empty() {
            continue;
        }
        let machine = card["machine"].as_str().unwrap_or(local).to_owned();
        if !seen.insert((machine.clone(), id.to_owned())) {
            continue;
        }
        let start = card["start"]
            .as_i64()
            .filter(|&s| s > 0)
            .or_else(|| card["published"].as_i64())
            .unwrap_or(0);
        if start <= 0 {
            continue;
        }
        let end = card["end"].as_i64();
        let last = card["last"]
            .as_i64()
            .unwrap_or_else(|| end.unwrap_or(start));
        let active = matches!(
            card["state"].as_str(),
            Some("active" | "waiting" | "paused")
        );
        if !active && last < input.since && start < input.since {
            continue;
        }
        let lane = match_lane(lanes, &machine, card);
        out.push(CardItem {
            card,
            id: id.to_owned(),
            machine,
            lane,
            start,
            end,
        });
    }
    out
}

fn match_lane(lanes: &Lanes, machine: &str, card: &Value) -> Option<(String, String)> {
    let agent = text(&card["agent"]);
    if !agent.is_empty() {
        let key = (machine.to_owned(), agent.to_owned());
        if lanes.contains_key(&key) {
            return Some(key);
        }
    }
    let dir = card["dir"].as_str().filter(|d| !d.is_empty())?;
    let mut matches = lanes.iter().filter(|((id, agent), lane)| {
        id == machine && !agent.is_empty() && lane.dir.as_str() == Some(dir)
    });
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first.0.clone())
}

fn turn_stop(turn: &Value, next: Option<&Value>, now: i64) -> i64 {
    let start = turn["start"].as_i64().unwrap_or(0);
    if let Some(end) = turn["end"].as_i64() {
        return end.max(start);
    }
    if turn["state"] == "running" {
        return now.max(start);
    }
    let seen = turn["last_seen"].as_i64().unwrap_or(start).max(start);
    next.and_then(|n| n["start"].as_i64())
        .map_or(seen, |ns| seen.min(ns))
        .max(start)
}

#[allow(clippy::too_many_arguments)]
fn build_card_task(
    item: &CardItem<'_>,
    turns: Vec<Value>,
    lanes: &Lanes,
    input: &Input,
    commit_landings: &HashMap<&str, Value>,
    claimed_changes: &mut HashSet<String>,
    claimed_commits: &mut HashSet<String>,
) -> Value {
    let card = item.card;
    let mut landing_map: BTreeMap<String, Value> = BTreeMap::new();
    for commit in card["landed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        claimed_commits.insert(commit.to_owned());
        let row = commit_landings.get(commit).cloned().unwrap_or_else(|| {
            let meta = input.commits.get(commit);
            let shared = input
                .unshared
                .as_ref()
                .map(|u| !u.iter().any(|x| x == commit));
            json!({
                "commit": commit,
                "time": item.end.unwrap_or(item.start),
                "subject": meta["subject"],
                "files": meta["files"],
                "files_total": meta["files_total"],
                "shared": shared,
                "conflicts": 0,
                "rejected": 0,
            })
        });
        landing_map.entry(commit.to_owned()).or_insert(row);
    }
    for turn in &turns {
        for l in turn["landings"].as_array().into_iter().flatten() {
            if let Some(commit) = l["commit"].as_str() {
                claimed_commits.insert(commit.to_owned());
                landing_map
                    .entry(commit.to_owned())
                    .or_insert_with(|| l.clone());
            }
        }
    }
    let mut landings: Vec<Value> = landing_map.into_values().collect();
    landings.sort_by_key(|l| l["time"].as_i64());

    let mut changes: Vec<Value> = Vec::new();
    let mut seen_changes: HashSet<String> = HashSet::new();
    let mut conflicts: BTreeSet<String> = BTreeSet::new();
    for cid in card["pending"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        claimed_changes.insert(cid.to_owned());
        if seen_changes.insert(cid.to_owned())
            && let Some(c) = input.changes.all.get(cid)
        {
            if let Some(fs) = &c.conflict {
                conflicts.extend(fs.iter().cloned());
            }
            changes.push(change_row(cid, c));
        }
    }
    if let Some(key) = &item.lane
        && let Some(lane) = lanes.get(key)
    {
        for c in &lane.changes {
            let cid = text(&c["change"]);
            if cid.is_empty() || seen_changes.contains(cid) {
                continue;
            }
            let c_start = c["start"].as_i64().unwrap_or(0);
            let c_end = c["end"].as_i64().unwrap_or(c_start);
            if c_end >= item.start && item.end.is_none_or(|e| c_start <= e) {
                claimed_changes.insert(cid.to_owned());
                seen_changes.insert(cid.to_owned());
                for f in c["conflict"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    conflicts.insert(f.to_owned());
                }
                changes.push(c.clone());
            }
        }
    }

    let mut actual_set: BTreeSet<String> = BTreeSet::new();
    for f in card["actual"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        actual_set.insert(f.to_owned());
    }
    for l in &landings {
        for f in l["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            actual_set.insert(f.to_owned());
        }
    }
    for f in &conflicts {
        actual_set.insert(f.clone());
    }
    let declared_total = card["actual_total"].as_u64().unwrap_or(0) as usize;
    let actual_total = actual_set.len().max(declared_total);
    let actual: Vec<String> = actual_set.into_iter().take(MAX_ACTUAL).collect();

    let mut last = card["last"].as_i64().unwrap_or(item.start).max(item.start);
    if let Some(end) = item.end {
        last = last.max(end);
    }
    for t in &turns {
        let t_end = t["end"]
            .as_i64()
            .or_else(|| t["last_seen"].as_i64())
            .or_else(|| t["start"].as_i64())
            .unwrap_or(0);
        last = last.max(t_end);
    }
    for l in &landings {
        last = last.max(l["time"].as_i64().unwrap_or(0));
    }

    let (host, session) = resolve_actor(card, item.lane.as_ref());
    let mut row = json!({
        "id": item.id,
        "auto": card["auto"] == true,
        "goal": card["goal"],
        "state": card["state"],
        "reason": card["reason"],
        "waiting_for": card["waiting_for"],
        "wait": card["wait"],
        "confirmed": card["confirmed"],
        "live_landings": card["live_landings"],
        "machine": item.machine,
        "agent": host,
        "session": session,
        "dir": card["dir"],
        "start": item.start,
        "end": item.end,
        "last": last,
        "published": card["published"],
        "minutes": card["minutes"],
        "done_when": card["done_when"],
        "plan": card["plan"],
        "bounds": array_or_empty(&card["bounds"]),
        "alters": array_or_empty(&card["alters"]),
        "tests": array_or_empty(&card["tests"]),
        "after": array_or_empty(&card["after"]),
        "follows": card["follows"],
        "to": card["to"],
        "model": card["model"],
        "effort": card["effort"],
        "on": card["on"],
        "order": card["order"],
        "result": card["result"],
        "result_from": card["result_from"],
        "lessons": array_or_empty(&card["lessons"]),
        "files": array_or_empty(&card["files"]),
        "actual": actual,
        "actual_total": actual_total,
        "conflict": conflicts.into_iter().collect::<Vec<_>>(),
        "turns": turns,
        "landings": landings,
        "changes": changes,
    });
    row["left"] = array_or_empty(&card["left"]);
    row["replaced_by"] = card["replaced_by"].clone();
    clip_card(&mut row);
    row
}

fn resolve_actor(card: &Value, lane: Option<&(String, String)>) -> (String, String) {
    let raw = text(&card["agent"]);
    if !raw.is_empty() {
        let (h, s) = raw.split_once('/').unwrap_or((raw, ""));
        return (h.to_owned(), s.to_owned());
    }
    if let Some((_, agent)) = lane
        && !agent.is_empty()
    {
        let (h, s) = agent.split_once('/').unwrap_or((agent, ""));
        return (h.to_owned(), s.to_owned());
    }
    (text(&card["to"]).to_owned(), String::new())
}

fn array_or_empty(v: &Value) -> Value {
    if v.is_array() { v.clone() } else { json!([]) }
}

fn change_row(id: &str, c: &Change) -> Value {
    json!({
        "change": id,
        "title": c.title,
        "start": c.start,
        "end": c.last,
        "open": c.open,
        "conflict": c.conflict,
        "landings": [],
        "turn": Value::Null,
    })
}

fn build_unclaimed_changes(
    lanes: &Lanes,
    input: &Input,
    local: &str,
    claimed_changes: &HashSet<String>,
    claimed_commits: &HashSet<String>,
    claimed_turns: &HashSet<((String, String), i64, usize)>,
) -> Vec<Value> {
    let mut out = Vec::new();
    for (cid, c) in &input.changes.all {
        if claimed_changes.contains(cid) {
            continue;
        }
        if !c.open && c.landings.is_empty() {
            continue;
        }
        if !c.landings.is_empty()
            && c.landings
                .iter()
                .all(|l| claimed_commits.contains(&l.commit))
        {
            continue;
        }
        if !c.open && c.last < input.since {
            continue;
        }
        let machine = c.machine.as_deref().unwrap_or(local).to_owned();
        let agent_raw = c.agent.as_deref().unwrap_or("");
        let (host, session) = agent_raw.split_once('/').unwrap_or((agent_raw, ""));
        let key = (machine.clone(), agent_raw.to_owned());
        let lane = lanes.get(&key);

        let mut landings: Vec<Value> = c
            .landings
            .iter()
            .filter(|l| !claimed_commits.contains(&l.commit))
            .map(|l| landing(input, l, c))
            .collect();
        landings.sort_by_key(|l| l["time"].as_i64());

        let mut turns = Vec::new();
        if let Some(lane) = lane {
            let made = c.versions.values().copied().max().unwrap_or(c.start);
            if let Some(ti) = lane
                .turns
                .iter()
                .rposition(|t| t["start"].as_i64().is_some_and(|s| s <= made))
                && let Some(t_start) = lane.turns[ti]["start"].as_i64()
                && !claimed_turns.contains(&(key.clone(), t_start, ti))
            {
                turns.push(lane.turns[ti].clone());
            }
        }

        let mut actual_set: BTreeSet<String> = BTreeSet::new();
        for l in &landings {
            for f in l["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                actual_set.insert(f.to_owned());
            }
        }
        let conflict = c.conflict.clone().unwrap_or_default();
        for f in &conflict {
            actual_set.insert(f.clone());
        }
        let actual_total = actual_set.len();
        let actual: Vec<String> = actual_set.into_iter().take(MAX_ACTUAL).collect();

        let goal = turns
            .first()
            .and_then(|t| t["text"].as_str())
            .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()))
            .or_else(|| {
                landings
                    .first()
                    .and_then(|l| l["subject"].as_str())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| (!c.title.is_empty()).then_some(c.title.as_str()))
            .unwrap_or("未建卡改动");

        let short = &cid[..cid.len().min(8)];
        let dir = lane.map(|l| l.dir.clone()).unwrap_or(Value::Null);
        let state = if c.open { "active" } else { "closed" };
        let end = (!c.open).then_some(c.last);
        let changes = if c.open {
            vec![change_row(cid, c)]
        } else {
            vec![]
        };

        let mut row = json!({
            "id": format!("chg-{short}"),
            "auto": true,
            "goal": goal,
            "state": state,
            "reason": (!c.open).then_some("done"),
            "wait": Value::Null,
            "machine": machine,
            "agent": host,
            "session": session,
            "dir": dir,
            "start": c.start,
            "end": end,
            "last": c.last,
            "published": Value::Null,
            "minutes": Value::Null,
            "done_when": Value::Null,
            "plan": Value::Null,
            "bounds": [],
            "alters": [],
            "tests": [],
            "after": [],
            "follows": Value::Null,
            "to": Value::Null,
            "model": Value::Null,
            "effort": Value::Null,
            "on": Value::Null,
            "order": Value::Null,
            "result": Value::Null,
            "result_from": Value::Null,
            "lessons": [],
            "files": [],
            "actual": actual,
            "actual_total": actual_total,
            "conflict": conflict,
            "turns": turns,
            "landings": landings,
            "changes": changes,
        });
        row["left"] = json!([]);
        row["replaced_by"] = Value::Null;
        clip_card(&mut row);
        out.push(row);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::{Changes, Commits, Input, build};
    use serde_json::{Value, json};
    use std::collections::{BTreeMap, HashMap};

    #[test]
    fn card_wait_is_preserved_in_work_tasks() {
        let repo = json!("demo");
        let decisions = json!([]);
        let changes = Changes::default();
        let commits = Commits::default();
        let distance = HashMap::new();
        let input = Input {
            now: 1000,
            since: 0,
            repo: &repo,
            decisions: &decisions,
            errors: vec![],
            local_machine: Some("m1"),
            turns: None,
            titles: Value::Null,
            cards: &[json!({
                "id": "c81f03aa",
                "auto": false,
                "goal": "等额度续做",
                "state": "waiting",
                "reason": null,
                "to": "codex",
                "model": "m1",
                "effort": "high",
                "start": 900,
                "last": 950,
                "wait": {"reason": "quota", "check_at": 1600, "since": 950}
            })],
            reported: None,
            machines: &[],
            machine_names: BTreeMap::new(),
            shared: None,
            changes: &changes,
            commits: &commits,
            unshared: None,
            distance: &distance,
        };
        let out = build(&input);
        let task = &out["tasks"][0];
        assert_eq!(task["wait"]["reason"], "quota");
        assert_eq!(task["wait"]["check_at"], 1600);
        assert_eq!(task["wait"]["since"], 950);
    }
}
