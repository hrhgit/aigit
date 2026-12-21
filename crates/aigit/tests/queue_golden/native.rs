//! Passive reads of the AIGITDB1 primary records. Check the facts independently
//! of the kernel's secondary indexes, including immediately after a crash step.
use crate::observe::DbRow;
use crate::replay::CandSnapshot;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const META: u8 = 1;
const CHANGE: u8 = 2;
const VERSION: u8 = 6;
const LANDING: u8 = 10;
const QUEUE: u8 = 20;
const VERDICT: u8 = 26;

pub struct Db(aigit_store::Database);

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
struct Landing {
    main_commit: String,
    change_id: String,
    version: String,
    step_no: i64,
    batch_ord: i64,
    reverted_by: Option<String>,
}

impl Db {
    pub fn open(path: &Path) -> Self {
        Self(aigit_store::Database::open(path, false).unwrap())
    }

    fn rows<T: DeserializeOwned>(&self, tag: u8) -> Vec<T> {
        self.0
            .scan(&[tag]..&[tag + 1], false, usize::MAX)
            .unwrap()
            .into_iter()
            .map(|(_, bytes)| serde_json::from_slice(&bytes).unwrap())
            .collect()
    }

    pub fn queue(&self) -> Vec<DbRow> {
        self.rows(QUEUE)
    }

    pub fn main(&self) -> String {
        let name = b"last_main";
        let mut key = vec![META];
        key.extend_from_slice(&(name.len() as u64).to_be_bytes());
        key.extend_from_slice(name);
        serde_json::from_slice(&self.0.get(&key).unwrap().unwrap()).unwrap()
    }

    pub fn active(&self) -> CandSnapshot {
        self.queue()
            .into_iter()
            .filter(|r| r.outcome.is_none())
            .map(|r| (r.id, (r.candidate, r.main_at)))
            .collect()
    }

    pub fn change_of(&self, entry: i64) -> Option<String> {
        self.queue()
            .into_iter()
            .find(|r| r.id == entry)
            .map(|r| r.change)
    }

    pub fn closed(&self) -> Vec<String> {
        self.rows::<Value>(CHANGE)
            .into_iter()
            .filter(|v| !v["closed"].is_null())
            .map(|v| v["id"].as_str().unwrap().to_string())
            .collect()
    }

    pub fn landings(&self) -> Vec<(String, String, String, bool)> {
        let versions: BTreeSet<_> = self
            .rows::<Value>(VERSION)
            .into_iter()
            .map(|v| {
                (
                    v["change"].as_str().unwrap().to_string(),
                    v["commit"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        #[derive(Deserialize)]
        struct Fact {
            row: Landing,
        }
        let mut facts = self.rows::<Fact>(LANDING);
        facts.sort_by_key(|f| (f.row.step_no, f.row.batch_ord));
        facts
            .into_iter()
            .map(|f| f.row)
            .filter(|r| versions.contains(&(r.change_id.clone(), r.version.clone())))
            .map(|r| {
                (
                    r.main_commit,
                    r.change_id,
                    r.version,
                    r.reverted_by.is_some(),
                )
            })
            .collect()
    }

    pub fn verdicts(&self, commit: &str) -> BTreeMap<String, String> {
        self.rows::<Value>(VERDICT)
            .into_iter()
            .filter(|v| v["commit"] == commit)
            .map(|v| {
                (
                    v["by"].as_str().unwrap().to_string(),
                    v["decision"].as_str().unwrap().to_lowercase(),
                )
            })
            .collect()
    }

    pub fn decision(&self, by: &str, commit: &str) -> Option<String> {
        self.verdicts(commit).get(by).cloned()
    }
}
