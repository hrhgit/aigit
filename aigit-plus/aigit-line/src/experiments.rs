use crate::repo::Repo;
use aigit_plugin_kit::{Error, Result, err};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const PREFIX: &str = "refs/aigit-line/try/";
const META: &str = "Aigit-Line-Meta";

#[derive(Deserialize, Serialize)]
pub struct Meta {
    pub base: String,
    pub dir: String,
    pub dir_id: String,
    pub session: Option<String>,
    pub description: Option<String>,
    pub result: Option<String>,
}

#[derive(Serialize)]
pub struct Version {
    pub number: u64,
    pub commit: String,
    pub tree: String,
    pub time: i64,
    #[serde(flatten)]
    pub meta: Meta,
}

#[derive(Default, Serialize)]
pub struct Experiment {
    pub id: String,
    pub versions: BTreeMap<u64, Version>,
    pub selected: Option<String>,
    pub outcome: Option<&'static str>,
    #[serde(skip)]
    pub warned: BTreeMap<String, String>,
}

impl Experiment {
    pub fn read(repo: &Repo) -> Result<Vec<Self>> {
        let format = format!(
            "--format=%(refname)%00%(objectname)%00%(tree)%00%(committerdate:unix)%00%(trailers:key={META},valueonly,unfold)%00"
        );
        let refs = repo.git.checked(&["for-each-ref", &format, PREFIX])?;
        let fields = refs.stdout.strip_suffix(b"\0\n").unwrap_or(&refs.stdout);
        if fields.is_empty() {
            return Ok(Vec::new());
        }
        let fields: Vec<_> = fields.split(|byte| *byte == 0).collect();
        let (rows, extra) = fields.as_chunks::<5>();
        if !extra.is_empty() {
            return err("format", "无法读取实验引用");
        }
        let mut experiments = BTreeMap::<String, Self>::new();
        for [reference, commit, tree, time, metadata] in rows {
            let reference = String::from_utf8_lossy(reference);
            let (id, kind) = reference
                .trim_start_matches('\n')
                .strip_prefix(PREFIX)
                .and_then(|s| s.split_once('/'))
                .ok_or_else(|| Error::new("format", "无法读取实验引用名称"))?;
            let item = experiments.entry(id.to_owned()).or_insert_with(|| Self {
                id: id.into(),
                ..Self::default()
            });
            let commit = String::from_utf8_lossy(commit).into_owned();
            match kind {
                "selected" => item.selected = Some(commit),
                "ended-land" => item.outcome = Some("chosen"),
                "ended-none" => item.outcome = Some("none"),
                "warn-stale" | "warn-missing" => {
                    item.warned.insert(kind.into(), commit);
                }
                _ => item.read_version(kind, commit, tree, time, metadata)?,
            }
        }
        let all: Vec<_> = experiments.into_values().collect();
        if all.iter().any(|e| !e.versions.contains_key(&0)) {
            return err("format", "实验缺少第 0 版");
        }
        Ok(all)
    }

    fn read_version(
        &mut self,
        kind: &str,
        commit: String,
        tree: &[u8],
        time: &[u8],
        metadata: &[u8],
    ) -> Result<()> {
        let number = kind
            .parse()
            .map_err(|_| Error::new("format", format!("未知实验引用 {kind}")))?;
        let time = String::from_utf8_lossy(time)
            .parse()
            .map_err(|_| Error::new("format", "实验提交时间无效"))?;
        let meta = serde_json::from_slice(metadata)?;
        self.versions.insert(
            number,
            Version {
                number,
                commit,
                time,
                meta,
                tree: String::from_utf8_lossy(tree).into_owned(),
            },
        );
        Ok(())
    }

    pub fn first(&self) -> &Version {
        &self.versions[&0]
    }

    pub fn last(&self) -> &Version {
        self.versions.last_key_value().unwrap().1
    }

    pub fn active(&self) -> bool {
        self.outcome.is_none()
    }

    pub fn hold(&self) -> String {
        hold_key(&self.id)
    }

    pub fn reference(&self, kind: &str) -> String {
        reference(&self.id, kind)
    }

    pub fn append(&self, repo: &Repo, tree: &str, meta: &Meta) -> Result<u64> {
        let number = self.last().number + 1;
        let commit = version_commit(repo, number, tree, meta)?;
        update(
            repo,
            &format!("create {} {commit}\n", self.reference(&number.to_string())),
        )?;
        Ok(number)
    }
}

pub fn hold_key(id: &str) -> String {
    format!("aigit-line-try-{id}")
}

pub fn reference(id: &str, kind: &str) -> String {
    format!("{PREFIX}{id}/{kind}")
}

pub fn active_ref(dir_id: &str) -> String {
    format!("refs/aigit-line/active/{dir_id}")
}

pub fn update(repo: &Repo, commands: &str) -> Result<()> {
    repo.git
        .run_input(&["update-ref", "--stdin"], Some(commands.as_bytes()))?
        .checked(|| "更新实验引用".into())?;
    Ok(())
}

pub fn version_commit(repo: &Repo, number: u64, tree: &str, meta: &Meta) -> Result<String> {
    let topic = meta
        .result
        .as_deref()
        .or(meta.description.as_deref())
        .unwrap_or("");
    let subject = topic.lines().next().unwrap_or("");
    let message = format!(
        "实验第 {number} 版 {subject}\n\n{META}: {}\n",
        serde_json::to_string(meta)?
    );
    repo.commit_tree(tree, Some(&meta.base), &message)
}
