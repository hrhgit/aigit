//! 谁在改什么（按机器、目录）和会撞的地方。

use super::Ctx;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum MachineKey {
    Local,
    Remote(String),
    Unknown,
}

/// 按机器分好的目录，和去了重的冲突。
pub fn build(ctx: &Ctx, dirs: Option<&Value>) -> (Value, Value) {
    let agent = ctx.plugin("agent");
    let local_machine: Option<String> = ctx.raw.machine.clone();
    // 机器键 → 这台机器上的目录。本机目录与未知机器的改动分开建键，避免 `None == None` 误标 `local: true`。
    let mut machines: BTreeMap<MachineKey, Vec<Value>> = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let local_dirs = dirs.and_then(|d| d["dirs"].as_array());
    for d in local_dirs.into_iter().flatten() {
        let change = d["change"].as_str();
        let mut row = dir_row(ctx, change, d["dir"].clone());
        row["branch"] = d["branch"].clone();
        row["agent"] = agent_of(agent, d["dir"].as_str());
        row["state"] = state_of(agent, &row["agent"]);
        if let Some(c) = change {
            seen.insert(c.to_string());
        }
        machines.entry(MachineKey::Local).or_default().push(row);
    }
    // 别的进行中的改动：别的机器上的，或者目录已经不在了的。
    let open = ctx.changes.and_then(|c| c["changes"].as_array());
    for c in open.into_iter().flatten() {
        let Some(id) = c["id"].as_str() else { continue };
        if seen.contains(id) || c["state"] != "open" {
            continue;
        }
        let dir = ctx.show(id).map(|s| &s["dir"]);
        let machine = dir.and_then(|d| d["machine"].as_str()).map(str::to_string);
        let mut row = dir_row(
            ctx,
            Some(id),
            dir.map_or(Value::Null, |d| d["path"].clone()),
        );
        row["gone"] = dir.map_or(Value::Null, |d| d["gone"].clone());
        let here = machine.is_some() && machine == local_machine;
        if here {
            row["agent"] = agent_of(agent, row["dir"].as_str());
            row["state"] = state_of(agent, &row["agent"]);
        }
        let key = if here {
            MachineKey::Local
        } else {
            match machine {
                Some(m) => MachineKey::Remote(m),
                None => MachineKey::Unknown,
            }
        };
        machines.entry(key).or_default().push(row);
    }
    let mut reports = BTreeMap::new();
    if let Some(multi) = ctx.plugin("multi") {
        for m in multi["machines"].as_array().into_iter().flatten() {
            let Some(id) = m["machine"].as_str() else {
                continue;
            };
            let key = if Some(id) == local_machine.as_deref() {
                MachineKey::Local
            } else {
                MachineKey::Remote(id.into())
            };
            if m["forgotten"] != true {
                machines.entry(key).or_default();
            }
            reports.insert(id, m);
        }
    }
    let list: Vec<Value> = machines
        .into_iter()
        .map(|(key, dirs)| {
            let (id, local) = match key {
                MachineKey::Local => (local_machine.clone(), true),
                MachineKey::Remote(m) => (Some(m), false),
                MachineKey::Unknown => (None, false),
            };
            let mut row=json!({"machine":id,"name":machine_name(&dirs),"local":local,"dirs":dirs});
            if let Some(m)=id.as_deref().and_then(|id|reports.get(id)) {
                if m["name"].as_str().is_some_and(|s|!s.is_empty()) {
                    row["name"]=m["name"].clone();
                }
                row["sync"]=json!({
                    "written":m["written"],"main":m["main"],"synced_shared":m["synced_shared"],
                    "stale":m["stale"],"missing":m["missing_on_remote"],"forgotten":m["forgotten"],"facts":m["facts"]
                });
            }
            row
        })
        .collect();
    (Value::Array(list), conflicts(ctx))
}

/// 一个目录（或一个改动）的一行。
fn dir_row(ctx: &Ctx, change: Option<&str>, dir: Value) -> Value {
    let mut row = json!({
        "dir": dir, "branch": null, "change": change, "title": null, "who": null, "who_text": null,
        "version": null, "version_seq": null, "files": [], "files_total": 0, "conflicts": 0, "versions": 0, "landed": 0, "updated": null,
        "gone": false, "agent": null, "state": null,
    });
    let Some(id) = change else {
        return row;
    };
    let (who, text) = ctx.who(id);
    row["who"] = who;
    row["who_text"] = json!(text);
    row["title"] = ctx.title(id);
    if let Some(c) = ctx.change(id) {
        for k in ["conflicts", "versions", "landed"] {
            row[k] = c[k].clone();
        }
    }
    if let Some(show) = ctx.show(id) {
        row["updated"] = show["version"]["created"].clone();
        row["version"] = show["version"]["commit"].clone();
        row["version_seq"] = show["version"]["seq"].clone();
        let commit = show["version"]["commit"].as_str().unwrap_or("");
        if let Some((files, total)) = ctx.raw.files.get(commit) {
            row["files"] = json!(files);
            row["files_total"] = json!(total);
        }
    }
    row
}

/// 机器的名字：目录里谁的三段名字里有机器名就用它。
fn machine_name(dirs: &[Value]) -> Value {
    let named = dirs.iter().find_map(|d| d["who"]["machine"].as_str());
    named.map_or(Value::Null, |n| json!(n))
}

/// `aigit agent status` 里这个目录的那一项，挑页面要的字段。
fn agent_of(agent: Option<&Value>, dir: Option<&str>) -> Value {
    let (Some(agent), Some(dir)) = (agent, dir) else {
        return Value::Null;
    };
    let list = agent["dirs"].as_array();
    let Some(d) = list.into_iter().flatten().find(|d| d["dir"] == dir) else {
        return json!({});
    };
    let todos = d["held"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|h| h["todo"] == true)
        .count();
    json!({
        "session": d["session"], "session_ended": d["session_ended"], "last_hook": d["last_hook"],
        "idle": d["idle"], "blocked": d["blocked"], "main_conflict": d["main_conflict"],
        "alarms": d["alarms"].as_array().map_or(0, Vec::len),
        "held": d["held"].as_array().map_or(0, Vec::len),
        "todos": todos,
    })
}

/// 忙着、闲着、卡住了、没有会话；没装 `aigit-agent`（或看不到这台机器）是 `null`。
/// `blocked` 是历史累计统计，不代表当前卡住；现状看报警、主干冲突和未办的要办附注。
fn state_of(agent: Option<&Value>, a: &Value) -> Value {
    if agent.is_none() || a.is_null() {
        return Value::Null;
    }
    let state = if a["session"].is_null() || !a["session_ended"].is_null() {
        "none"
    } else if a["alarms"].as_u64().unwrap_or(0) > 0
        || !a["main_conflict"].is_null()
        || a["todos"].as_u64().unwrap_or(0) > 0
    {
        "stuck"
    } else if a["idle"].is_number() {
        "idle"
    } else {
        "busy"
    };
    json!(state)
}

/// 改动之间、改动和主干之间的冲突，每对一项。
fn conflicts(ctx: &Ctx) -> Value {
    let mut seen = BTreeSet::new();
    let mut list = vec![];
    for (id, show) in &ctx.raw.shows {
        let Ok(show) = show else { continue };
        for c in show["conflicts"].as_array().into_iter().flatten() {
            let with = c["with"].as_str();
            let key = match with {
                Some(w) if w < id.as_str() => (w.to_string(), id.clone()),
                Some(w) => (id.clone(), w.to_string()),
                None => (id.clone(), String::new()),
            };
            if !seen.insert(key) {
                continue;
            }
            list.push(json!({
                "a": ctx.brief(id),
                "b": with.map_or(Value::Null, |w| ctx.brief(w)),
                "paths": c["paths"], "since": c["since"],
            }));
        }
    }
    Value::Array(list)
}

/// 交叉检查挑出来、还在的会坏的调用。没装 `aigit-crosscheck` 是 `null`。
pub fn crosscheck(ctx: &Ctx) -> Value {
    let Some(cc) = ctx.plugin("crosscheck") else {
        return Value::Null;
    };
    let hits = cc["hits"].as_array().into_iter().flatten();
    let active = hits.filter(|h| h["active"] == true).map(|h| {
        let change = h["change"].as_str().unwrap_or("");
        let a = ctx.brief_with_landing(change, ctx.landing_by(h["landing"].as_str(), Some(change)));
        let b = h["other"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map_or(Value::Null, |other| {
                let landing = ctx.landing_by(h["other_landing"].as_str(), Some(other));
                ctx.brief_with_landing(other, landing)
            });
        json!({
            "a": a, "b": b, "kind": h["kind"], "key": h["key"],
            "file": h["at"]["file"], "text": h["text"], "since": h["first_seen"],
        })
    });
    Value::Array(active.collect())
}
