//! 共有主干只走第一父。版本的提交时间决定落地挂在哪次请求下。
use crate::sheets::Machines;
use aigit_multi_kit::{Repo, manifest::Manifest};
use aigit_plugin_kit::{Result, git::trailers};
use aigit_web_kit::work::{Change, Changes, Commits, Landing};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

#[derive(Default)]
pub struct History {
    head: Option<String>,
    line: Vec<String>,
    metadata: HashMap<String, Commit>,
    pub commits: Commits,
}

struct Commit {
    time: i64,
    machine: Option<String>,
    agent: Option<String>,
    change: Option<String>,
    version: Option<String>,
}

impl Commit {
    fn parse(record: &str) -> Option<(&str, Self)> {
        let mut fields = record.splitn(3, '\x1f');
        let id = fields.next()?;
        let time = fields.next()?.parse().ok()?;
        let body = fields.next()?;
        let trailer = |key| trailers(body, key).pop().filter(|s| !s.is_empty());
        Some((
            id,
            Self {
                time,
                machine: trailer("Aigit-Machine")
                    .and_then(|s| s.split_whitespace().next().map(str::to_owned)),
                agent: trailer("Aigit-Agent"),
                change: trailer("Aigit-Change"),
                version: trailer("Aigit-Version").filter(|s| is_oid(s)),
            },
        ))
    }
}

fn is_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl History {
    fn load(&mut self, repo: &Repo, ids: impl Iterator<Item = String>) -> Result<()> {
        let missing: Vec<_> = ids
            .filter(|id| !self.metadata.contains_key(id))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        for batch in missing.chunks(200) {
            let mut args = vec![
                "log",
                "--no-walk=unsorted",
                "--ignore-missing",
                "-z",
                "--format=%H%x1f%ct%x1f%B",
            ];
            args.extend(batch.iter().map(String::as_str));
            let out = repo.checked(&args)?;
            for record in out.records() {
                if let Some((id, commit)) = Commit::parse(&record) {
                    self.metadata.insert(id.into(), commit);
                }
            }
        }
        Ok(())
    }

    pub fn read(
        &mut self,
        repo: &Repo,
        shared: Option<&str>,
        since: i64,
        machines: &mut Machines<'_>,
    ) -> Result<Changes> {
        if self.head.as_deref() != shared {
            self.line = match shared {
                Some(head) => repo
                    .ok(&[
                        "rev-list",
                        "--first-parent",
                        &format!("--since=@{since}"),
                        head,
                    ])?
                    .lines()
                    .rev()
                    .map(str::to_owned)
                    .collect(),
                None => vec![],
            };
            self.load(repo, self.line.clone().into_iter())?;
            self.head = shared.map(str::to_owned);
        }
        self.line.retain(|id| self.metadata[id].time >= since);
        let open = machines
            .active
            .iter()
            .flat_map(|m| m.changes.values().filter_map(|c| c.latest.as_deref()));
        let versions: Vec<_> = self
            .line
            .iter()
            .filter_map(|id| self.metadata[id].version.clone())
            .chain(open.clone().filter(|v| is_oid(v)).map(str::to_owned))
            .collect();
        self.load(repo, versions.into_iter())?;
        let card_commits = machines.cards.iter().flat_map(|c| {
            c["landed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
        });
        self.commits.load(
            repo,
            self.line
                .iter()
                .map(String::as_str)
                .chain(open.filter(|id| self.metadata.contains_key(*id)))
                .chain(card_commits),
        );
        let mut changes = Changes::default();
        for id in &self.line {
            self.landing(&mut changes, id, &machines.forgotten);
        }
        for machine in &machines.active {
            self.open(&mut changes, machine, &mut machines.errors);
        }
        Ok(changes)
    }

    fn landing(&self, changes: &mut Changes, id: &str, forgotten: &BTreeSet<String>) {
        let commit = &self.metadata[id];
        let version = commit
            .version
            .as_ref()
            .and_then(|oid| self.metadata.get(oid));
        let made = version.map_or(commit.time, |v| v.time);
        let mut agent = commit
            .agent
            .clone()
            .or_else(|| version.and_then(|v| v.agent.clone()));
        let machine = commit
            .machine
            .clone()
            .or_else(|| version.and_then(|v| v.machine.clone()));
        // 旧落地仍在主干，别让共用整理把注销的机器补回名单。
        let machine = if machine.as_ref().is_some_and(|id| forgotten.contains(id)) {
            agent = None;
            None
        } else {
            machine
        };
        let key = commit.change.clone().unwrap_or_else(|| id.to_owned());
        let change = changes.all.entry(key).or_insert_with(|| Change {
            start: made,
            title: self.commits.get(id)["subject"]
                .as_str()
                .unwrap_or_default()
                .into(),
            ..Default::default()
        });
        change.machine = Some(machine.unwrap_or_default());
        change.agent = agent.clone();
        change.last = commit.time;
        if let Some(oid) = &commit.version {
            change.versions.insert(oid.clone(), made);
        }
        change.landings.push(Landing {
            commit: id.into(),
            time: commit.time,
            made,
            agent,
        });
    }

    fn open(&self, changes: &mut Changes, machine: &Manifest, errors: &mut Vec<Value>) {
        for (id, entry) in &machine.changes {
            let version = entry
                .latest
                .as_ref()
                .and_then(|oid| self.metadata.get(oid).map(|v| (oid, v)));
            let change = changes.all.entry(id.clone()).or_default();
            change.open = true;
            change.machine = Some(machine.machine.clone());
            if let Some((oid, v)) = version {
                change.title = title(self.commits.get(oid));
                change.agent = v.agent.clone();
                if change.landings.is_empty() {
                    change.start = v.time;
                }
                change.last = v.time;
                change.versions.insert(oid.clone(), v.time);
            } else {
                errors.push(json!({"machine":machine.machine,"what":machine.machine,"message":format!("改动 {id} 缺少版本提交")}));
            }
        }
    }
}

fn title(info: &Value) -> String {
    let mut text = info["files"]
        .as_array()
        .into_iter()
        .flatten()
        .take(2)
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("、");
    if let Some(n) = info["files_total"].as_u64().filter(|&n| n > 2) {
        text.push_str(&format!(" 等 {n} 个文件"));
    }
    text
}
