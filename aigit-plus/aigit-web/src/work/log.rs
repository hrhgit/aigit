//! 从中心事件里记下每个改动的经过。

use crate::cmd::aigit_json;
use crate::fetch::Source;
use aigit_web_kit::work::{Change, Changes, Landing};
use serde_json::Value;

const PAGE: usize = 1000;

#[derive(Default)]
pub(super) struct Log {
    seq: i64,
    pub changes: Changes,
}

impl Log {
    /// 只读上次以后的事件。读不出来就从头再来，不留半截。
    pub fn read_new(&mut self, source: &Source) -> Result<(), String> {
        loop {
            let (since, limit) = (self.seq.to_string(), PAGE.to_string());
            let args = ["events", "--since", &since, "--limit", &limit];
            let got = match aigit_json(&source.cwd, &args, source.timeout) {
                Ok(v) => v,
                Err(e) => {
                    *self = Self::default();
                    return Err(e);
                }
            };
            let events = got["events"].as_array().cloned().unwrap_or_default();
            for e in &events {
                self.seq = e["seq"].as_i64().unwrap_or(self.seq).max(self.seq);
                self.apply(e);
            }
            if events.len() < PAGE {
                return Ok(());
            }
        }
    }

    pub(super) fn apply(&mut self, e: &Value) {
        let (Some(id), Some(kind)) = (e["change"].as_str(), e["kind"].as_str()) else {
            return;
        };
        let (d, time) = (&e["data"], e["time"].as_i64().unwrap_or(0));
        let c = self
            .changes
            .all
            .entry(id.to_owned())
            .or_insert_with(|| Change {
                start: time,
                last: time,
                open: true,
                ..Change::default()
            });
        let agent = d["who"]["agent"].as_str().filter(|a| !a.is_empty());
        if matches!(kind, "opened" | "version" | "landed") {
            if let Some(agent) = agent {
                c.agent = Some(agent.to_owned());
            }
            if let Some(machine) = d["who"]["machine_id"].as_str() {
                c.machine = Some(machine.to_owned());
            }
        }
        match kind {
            "opened" => c.title = d["title"].as_str().unwrap_or("").to_owned(),
            "version" => {
                if let Some(version) = d["version"].as_str() {
                    c.versions.insert(version.to_owned(), time);
                }
            }
            "conflict_found" => {
                c.conflicts += 1;
                if d["with"].is_null() {
                    c.conflict = Some(paths(&d["paths"]));
                }
                return;
            }
            "conflict_cleared" => {
                if d["with"].is_null() {
                    c.conflict = None;
                }
                return;
            }
            "rejected" => c.rejected += 1,
            "landed" => {
                if let Some(commit) = d["main"].as_str() {
                    let version = d["version"].as_str().unwrap_or("");
                    c.landings.push(Landing {
                        commit: commit.to_owned(),
                        time,
                        made: c.versions.get(version).copied().unwrap_or(time),
                        agent: agent.map(str::to_owned).or_else(|| c.agent.clone()),
                    });
                }
            }
            "closed" => c.open = false,
            _ => {}
        }
        c.last = c.last.max(time);
    }
}

fn paths(v: &Value) -> Vec<String> {
    let list = v.as_array().into_iter().flatten();
    list.filter_map(Value::as_str).map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(kind: &str, time: i64, data: Value) -> Value {
        json!({"change": "c1", "kind": kind, "time": time, "data": data})
    }

    #[test]
    fn a_change_keeps_who_made_each_landed_version_and_when() {
        let mut log = Log::default();
        let who = |a: &str| json!({"agent": a, "machine_id": "m1"});
        log.apply(&event("opened", 10, json!({"title": "甲"})));
        log.apply(&event(
            "version",
            11,
            json!({"version": "v1", "who": who("codex/s1")}),
        ));
        log.apply(&event(
            "conflict_found",
            50,
            json!({"with": null, "paths": ["a"]}),
        ));
        let c = &log.changes.all["c1"];
        assert_eq!(
            (c.last, c.conflict.as_deref()),
            (11, Some(&["a".to_owned()][..]))
        );
        log.apply(&event("conflict_cleared", 60, json!({"with": null})));
        let landed = json!({"version": "v1", "main": "m", "who": {"agent": null}});
        log.apply(&event("landed", 70, landed));
        log.apply(&event("closed", 71, json!({"reason": "landed"})));
        let c = &log.changes.all["c1"];
        assert!(!c.open && c.conflict.is_none() && c.conflicts == 1);
        assert_eq!((c.landings[0].made, c.landings[0].time), (11, 70));
        assert_eq!(c.landings[0].agent.as_deref(), Some("codex/s1"));
        log.changes.forget_before(72);
        assert!(log.changes.all.is_empty());
    }
}
