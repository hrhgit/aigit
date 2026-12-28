//! `aigit settings`：列出全部设置，说清归谁、现在的值从哪来。

use super::machines::{self, Machine};
use super::manifest::{self, Values};
use super::{MANIFEST, adopt, declared, find, include, plugins};
use crate::Result;
use aigit_plugin_kit::git::{self, ConfigOriginEntry, Git, drop_cleared};
use aigit_plugin_kit::settings::{Kind, Scope, Setting, normalize_key};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, Serialize)]
pub struct Report {
    pub ok: bool,
    /// 主干上有没有 `.aigit/config`。没有时归仓库的设置还由各机自己写。
    pub managed: bool,
    pub problem: Option<adopt::Problem>,
    pub settings: Vec<Row>,
    /// 仓库设置里有、这台机器不认识的键。
    pub unknown: Vec<String>,
    /// 各机采用到哪，没接多机时是空的。
    pub machines: Vec<Machine>,
}

#[derive(Debug, Serialize)]
pub struct Row {
    #[serde(flatten)]
    pub setting: Setting,
    /// 在这个目录里真正生效的值，空的是用默认值。
    pub values: Vec<String>,
    /// 仓库里写的值，没写是 `null`。
    pub repo: Option<Vec<String>>,
    /// 这台机器上写着、但被仓库盖过的值。
    pub ignored: Vec<String>,
    /// 归仓库，却被工作目录级配置或命令行又改掉了。
    pub overridden: bool,
}

pub fn collect(git: &Git, start: &Path) -> Result<Report> {
    let mut all = declared(git, start)?;
    let main = git.main_commit()?;
    let sources = main.map(|main| manifest::sources(git, &main)).transpose()?;
    let blob = sources.as_ref().and_then(|s| s.get(MANIFEST));
    let problem = adopt::problem(git);
    // 写坏的文件读不出来，原因已经在 `problem` 里。
    let repo = match blob {
        Some(blob) if problem.is_some() => manifest::read(git, blob).unwrap_or_default(),
        Some(blob) => manifest::read(git, blob)?,
        None => Values::new(),
    };
    all.extend(plugins::undeclared(&all, &repo));
    let entries = git::config_list_with_origin_at(&git::discover_dirs(start, false)?)?;
    let managed = blob.is_some();
    let machines = machines::collect(git, start, blob.map(String::as_str))?;
    let rows = rows(&all, &repo, &entries, managed);
    let unknown = repo.keys().filter(|key| find(&all, key).is_none());
    Ok(Report {
        ok: true,
        managed,
        problem,
        unknown: unknown.cloned().collect(),
        settings: rows,
        machines,
    })
}

fn rows(all: &[Setting], repo: &Values, entries: &[ConfigOriginEntry], managed: bool) -> Vec<Row> {
    let mut effective: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let pairs = entries
        .iter()
        .map(|e| (e.key.clone(), Some(e.value.clone())));
    for (key, value) in drop_cleared(pairs.collect()) {
        effective.entry(key).or_default().extend(value);
    }
    let last_generated = entries.iter().rposition(include::from_generated);
    let mut rows = Vec::new();
    for setting in all {
        let keys: BTreeSet<String> = if setting.grouped() {
            let used = effective.keys().chain(repo.keys());
            used.filter(|key| setting.matches(key)).cloned().collect()
        } else {
            [setting.key.clone()].into()
        };
        for key in keys {
            let normal = normalize_key(&key);
            let mut values = effective.get(&normal).cloned().unwrap_or_default();
            if setting.kind != Kind::List {
                values = values
                    .pop()
                    .into_iter()
                    .map(|v| setting.plain(&v))
                    .collect();
            }
            let governed = managed && setting.scope == Scope::Repo;
            let written = |at: usize, e: &ConfigOriginEntry| {
                governed && e.key == normal && Some(at) < last_generated
            };
            let outside = entries.iter().enumerate();
            let ignored = outside
                .filter(|(at, e)| written(*at, e) && !include::from_generated(e))
                .map(|(_, e)| e.value.clone());
            let after = entries.iter().skip(last_generated.map_or(0, |at| at + 1));
            rows.push(Row {
                ignored: ignored.collect(),
                overridden: governed
                    && last_generated.is_some()
                    && after.into_iter().any(|e| e.key == normal),
                repo: repo.get(&normal).cloned(),
                values,
                setting: Setting {
                    key,
                    ..setting.clone()
                },
            });
        }
    }
    rows
}

pub fn render(report: &Report) -> String {
    let mut lines = Vec::new();
    if let Some(problem) = &report.problem {
        lines.push(format!("[警报] {}\n", problem.text));
    }
    for (scope, head) in [
        (Scope::Repo, "整个仓库（改了对所有机器生效）"),
        (Scope::Machine, "这台机器"),
    ] {
        lines.push(head.to_string());
        let mut group = "";
        let mine = report.settings.iter().filter(|r| r.setting.scope == scope);
        let mut mine: Vec<_> = mine.collect();
        // 几个插件的设置可以在同一组，归到这一组第一次出现的地方。
        let groups: Vec<_> = mine.iter().map(|r| r.setting.group.clone()).collect();
        mine.sort_by_key(|r| groups.iter().position(|g| *g == r.setting.group));
        for row in mine {
            if row.setting.group != group {
                group = &row.setting.group;
                if scope == Scope::Repo || group != head {
                    lines.push(format!("  {group}"));
                }
            }
            lines.push(format!("    {}", row.text(report.managed)));
        }
        lines.push(String::new());
    }
    if !report.managed {
        lines.push(format!(
            "主干上还没有 {MANIFEST}，归仓库的设置暂时各机用各机的。改任何一项就会建好它。"
        ));
    }
    if !report.unknown.is_empty() {
        let keys = report.unknown.join("、");
        lines.push(format!(
            "仓库里还有这台机器不认识的设置（插件没装或太旧）：{keys}"
        ));
    }
    lines.extend(machines::render(&report.machines));
    lines.join("\n").trim_end().to_string()
}

impl Row {
    fn text(&self, managed: bool) -> String {
        let s = &self.setting;
        let by_default = managed && s.scope == Scope::Repo && self.repo.is_none();
        let same = by_default && self.values.first() == s.default.as_ref();
        let value = if same || self.values.is_empty() {
            match &s.default {
                Some(default) => format!("{default}（默认）"),
                None => "没设".into(),
            }
        } else {
            self.values.join(" ")
        };
        let mut text = format!("{} = {value}  {}", s.key, s.title);
        if self.overridden {
            text += "  [被工作目录级配置或命令行改掉了]";
        } else if !self.ignored.is_empty() {
            text += &format!("  [本机写的 {} 不生效]", self.ignored.join(" "));
        } else if !managed && s.scope == Scope::Repo && !self.values.is_empty() {
            text += "  [只在这台机器上]";
        }
        text
    }
}
