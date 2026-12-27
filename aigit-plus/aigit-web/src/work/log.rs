//! 从事件里记下每个改动的经过，从 git 读落地提交的标题和文件。

use crate::cmd::aigit_json;
use crate::fetch::Source;
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

const PAGE: usize = 1000;
/// 一次落地最多列多少个文件。
const MAX_FILES: usize = 200;
/// 一条 git 命令最多问多少个提交。
const BATCH: usize = 200;

/// 一个改动到现在为止的经过。
#[derive(Default, Debug)]
pub struct Change {
    pub title: String,
    pub machine: Option<String>,
    pub agent: Option<String>,
    pub start: i64,
    /// 最后一次有动静，冲突的来去不算。
    pub last: i64,
    pub open: bool,
    /// 正和主干冲突的文件。
    pub conflict: Option<Vec<String>>,
    pub conflicts: u32,
    pub rejected: u32,
    /// 版本提交 → 记下它的时间。
    pub versions: HashMap<String, i64>,
    pub landings: Vec<Landing>,
}

#[derive(Debug)]
pub struct Landing {
    pub commit: String,
    pub time: i64,
    /// 落的那一版是什么时候记下的，用来对上是哪次请求做的。
    pub made: i64,
    pub agent: Option<String>,
}

#[derive(Default)]
pub struct Changes {
    seq: i64,
    pub all: BTreeMap<String, Change>,
}

impl Changes {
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
        let c = self.all.entry(id.to_owned()).or_insert_with(|| Change {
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

    /// 早就结束的不再留着；还开着的一直留着。
    pub fn forget_before(&mut self, since: i64) {
        self.all.retain(|_, c| c.open || c.last >= since);
    }

    pub fn landed_commits(&self) -> impl Iterator<Item = &str> {
        self.all
            .values()
            .flat_map(|c| &c.landings)
            .map(|l| l.commit.as_str())
    }
}

fn paths(v: &Value) -> Vec<String> {
    let list = v.as_array().into_iter().flatten();
    list.filter_map(Value::as_str).map(str::to_owned).collect()
}

/// 落地提交 → 标题和文件。提交不会变，读过就留着。
#[derive(Default)]
pub struct Commits(HashMap<String, Value>);

impl Commits {
    pub fn load<'a>(&mut self, git: &Git, wanted: impl Iterator<Item = &'a str>) {
        let mut old = std::mem::take(&mut self.0);
        let mut missing = vec![];
        for commit in wanted {
            match old.remove(commit) {
                Some(v) => {
                    self.0.insert(commit.to_owned(), v);
                }
                None => missing.push(commit),
            }
        }
        for batch in missing.chunks(BATCH) {
            let mut args = vec![
                "log",
                "--no-walk=unsorted",
                "--ignore-missing",
                "--diff-merges=first-parent",
                "--name-only",
                "-z",
                "--format=%x1e%H%x1f%s%x1f",
            ];
            args.extend(batch);
            let Ok(out) = git.run(&args) else { continue };
            if out.code == 0 {
                self.parse(&String::from_utf8_lossy(&out.stdout));
            }
        }
    }

    fn parse(&mut self, text: &str) {
        for record in text.split('\x1e').skip(1) {
            let mut fields = record.splitn(3, '\x1f');
            let (Some(commit), Some(subject), Some(rest)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let files: Vec<&str> = rest
                .split('\0')
                .map(|f| f.trim_start_matches('\n'))
                .filter(|f| !f.is_empty())
                .collect();
            let shown = &files[..files.len().min(MAX_FILES)];
            let value = json!({"subject": subject, "files": shown, "files_total": files.len()});
            self.0.insert(commit.to_owned(), value);
        }
    }

    pub fn get(&self, commit: &str) -> &Value {
        self.0.get(commit).unwrap_or(&Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: &str, time: i64, data: Value) -> Value {
        json!({"change": "c1", "kind": kind, "time": time, "data": data})
    }

    #[test]
    fn a_change_keeps_who_made_each_landed_version_and_when() {
        let mut log = Changes::default();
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
        let c = &log.all["c1"];
        assert_eq!(
            (c.last, c.conflict.as_deref()),
            (11, Some(&["a".to_owned()][..]))
        );
        log.apply(&event("conflict_cleared", 60, json!({"with": null})));
        let landed = json!({"version": "v1", "main": "m", "who": {"agent": null}});
        log.apply(&event("landed", 70, landed));
        log.apply(&event("closed", 71, json!({"reason": "landed"})));
        let c = &log.all["c1"];
        assert!(!c.open && c.conflict.is_none() && c.conflicts == 1);
        assert_eq!((c.landings[0].made, c.landings[0].time), (11, 70));
        assert_eq!(c.landings[0].agent.as_deref(), Some("codex/s1"));
        log.forget_before(72);
        assert!(log.all.is_empty());
    }

    #[test]
    fn commit_records_split_subject_and_files() {
        let mut commits = Commits::default();
        commits.parse("\x1eaa\x1f标题\x1f\0\na b.rs\0中文.md\0\x1ebb\x1f空\x1f\0");
        assert_eq!(commits.get("aa")["files"], json!(["a b.rs", "中文.md"]));
        assert_eq!(commits.get("bb")["files_total"], 0);
        assert!(commits.get("cc").is_null());
    }
}
