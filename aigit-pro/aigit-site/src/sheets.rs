//! 现状单按提交号缓存。消息只留单子所属机器的会话和请求。
use aigit_max_kit::MessageState;
use aigit_multi_kit::{
    Repo,
    manifest::{self, Manifest, ParsedManifest},
    refs,
};
use aigit_plugin_kit::{Result, git::cat_file_batch};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct Sheets {
    entries: BTreeMap<String, Sheet>,
}

struct Sheet {
    manifest: Option<Manifest>,
    forgotten: bool,
    report: Value,
    cards: Vec<Value>,
    errors: Vec<String>,
}

pub struct Machines<'a> {
    pub active: Vec<&'a Manifest>,
    pub forgotten: BTreeSet<String>,
    pub rows: Vec<Value>,
    pub reported: Vec<Value>,
    pub cards: Vec<Value>,
    pub errors: Vec<Value>,
}

impl Sheets {
    pub fn read(&mut self, repo: &Repo, refs: &BTreeMap<String, String>) -> Result<Machines<'_>> {
        let machines: Vec<_> = refs
            .iter()
            .filter_map(|(name, oid)| Some((refs::parse_machine_ref(name)?, oid)))
            .collect();
        let missing: Vec<_> = machines
            .iter()
            .filter(|(_, oid)| !self.entries.contains_key(*oid))
            .map(|(_, oid)| (*oid).clone())
            .collect();
        let fresh = manifest::read_commits_map(repo, &missing)?;
        let specs: Vec<_> = fresh
            .iter()
            .flat_map(|(oid, parsed)| {
                let Ok(ParsedManifest::Active(m)) = parsed else {
                    return vec![];
                };
                ["message", "card"]
                    .into_iter()
                    .filter(|key| m.facts.contains_key(*key))
                    .map(|key| format!("{oid}:fact-{key}"))
                    .collect::<Vec<_>>()
            })
            .collect();
        let mut facts = cat_file_batch(
            &repo.common_dir,
            &specs.iter().map(String::as_str).collect::<Vec<_>>(),
        )?
        .into_iter();
        for (oid, parsed) in fresh {
            self.entries.insert(oid, Sheet::read(parsed, &mut facts));
        }
        let mut rows = vec![];
        let mut errors = vec![];
        let mut reported = vec![];
        let mut cards = vec![];
        let mut active = vec![];
        let mut forgotten = BTreeSet::new();
        for (id, oid) in machines {
            let sheet = &self.entries[oid];
            if sheet.forgotten {
                forgotten.insert(id.to_owned());
                continue;
            }
            let mut row = json!({"machine":id});
            if let Some(m) = &sheet.manifest {
                if m.machine == id {
                    row = json!({"machine":id,"name":m.name,"site":m.site,"written":m.written,"main":m.main});
                    active.push(m);
                    reported.push(sheet.report.clone());
                    cards.extend(sheet.cards.iter().cloned());
                } else {
                    errors.push(error(id, "现状单机器号与引用不一致"));
                }
            }
            rows.push(row);
            errors.extend(sheet.errors.iter().map(|msg| error(id, msg)));
        }
        Ok(Machines {
            active,
            forgotten,
            rows,
            reported,
            cards,
            errors,
        })
    }
}

fn error(id: &str, msg: &str) -> Value {
    json!({"machine":id,"what":id,"message":msg})
}

impl Sheet {
    fn read(
        parsed: Result<ParsedManifest>,
        facts: &mut impl Iterator<Item = Option<Vec<u8>>>,
    ) -> Self {
        let mut sheet = Self {
            manifest: None,
            forgotten: false,
            report: Value::Null,
            cards: vec![],
            errors: vec![],
        };
        match parsed {
            Ok(ParsedManifest::Forgotten(_)) => sheet.forgotten = true,
            Ok(ParsedManifest::UnsupportedFormat { format, .. }) => {
                sheet.errors.push(format!("现状单格式 {format} 不受支持"))
            }
            Err(e) => sheet.errors.push(format!("读不懂现状单：{}", e.message)),
            Ok(ParsedManifest::Active(m)) => {
                if m.facts.contains_key("message") {
                    match facts.next().flatten() {
                        Some(bytes) => sheet.read_message(&m.machine, &bytes),
                        None => sheet.errors.push("缺少 fact-message".into()),
                    }
                }
                if m.facts.contains_key("card") {
                    let data = facts
                        .next()
                        .flatten()
                        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
                    match data
                        .and_then(|mut v| (v["format"] == 2).then(|| v["cards"].take()))
                        .and_then(|v| v.as_array().cloned())
                    {
                        Some(rows) => {
                            sheet.cards = rows
                                .into_iter()
                                .map(|mut card| {
                                    if card.is_object() {
                                        card["machine"] = json!(m.machine)
                                    }
                                    card
                                })
                                .collect()
                        }
                        None => sheet
                            .errors
                            .push("读不懂 fact-card，需要任务卡格式 2".into()),
                    }
                }
                sheet.manifest = Some(m);
            }
        }
        sheet
    }

    fn read_message(&mut self, id: &str, bytes: &[u8]) {
        let Ok(state) = serde_json::from_slice::<MessageState>(bytes) else {
            self.errors.push("读不懂 fact-message".into());
            return;
        };
        if let Err(e) = state.validate() {
            self.errors.push(format!("fact-message：{e}"));
            return;
        }
        let directory = state.directory();
        for e in directory.errors {
            self.errors
                .push(format!("读不懂 fact-message 的 {} 目录", e.extension));
        }
        let turns = directory.turns.get(id);
        let sessions = directory.sessions.get(id);
        self.report = json!({
            "machine": id, "local": false,
            "turns_at": turns.map(|r| r.seen_at), "turns": turns.map(|r| &r.turns),
            "sessions_at": sessions.map(|r| r.seen_at), "sessions": sessions.map(|r| &r.sessions),
        });
    }
}
