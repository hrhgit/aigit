use crate::checks::Check;
use crate::history::{History, Park};
use crate::trees::Paths;
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::fsutil::write_private_atomic;
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{Result, now};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

pub struct Store {
    pub root: PathBuf,
}

impl Store {
    pub fn new(git: &Git) -> Self {
        Self {
            root: git.data_dir.join("park"),
        }
    }

    pub fn read<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        match fs::read(self.root.join(name)) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, name: &str, item: &impl Serialize) -> Result<()> {
        write_private_atomic(
            &self.root.join(name),
            &serde_json::to_vec(item)?,
            true,
            true,
        )?;
        Ok(())
    }

    pub fn forget(&self, name: &str) -> Result<()> {
        match fs::remove_file(self.root.join(name)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn journal_names(&self) -> Result<Vec<String>> {
        let list = match fs::read_dir(&self.root) {
            Ok(list) => list,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut names = Vec::new();
        for file in list {
            let name = file?.file_name();
            if let Some(name) = name.to_str()
                && name
                    .strip_suffix(".json")
                    .is_some_and(crate::history::valid_id)
            {
                names.push(name.to_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    pub fn history(&self, git: &Git, main: &str, save: bool) -> Result<History> {
        let mut history = self.read::<History>("history.json")?.unwrap_or_default();
        if history.follow(git, main)? && save {
            self.save("history.json", &history)?;
        }
        Ok(history)
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Problem {
    pub reason: String,
    pub text: String,
    pub data: Value,
}

impl Problem {
    pub fn new(reason: &str, text: impl Into<String>, data: Value) -> Self {
        Self {
            reason: reason.to_owned(),
            text: text.into(),
            data,
        }
    }

    pub fn from_error(err: aigit_plugin_kit::Error) -> Self {
        Self::new(&err.code, err.message, Value::Null)
    }

    pub fn conflict(text: &str, paths: &Paths) -> Self {
        let files = paths.iter().cloned().collect::<Vec<_>>().join("、");
        Self::new("conflict", format!("{text}（{files}）"), json!(paths))
    }

    pub fn judge(text: &str, data: Value) -> Self {
        let names: Vec<_> = data["judge"]["new"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["name"].as_str())
            .collect();
        let text = if names.is_empty() {
            text.to_owned()
        } else {
            format!("{text}，新失败 {}", names.join("、"))
        };
        Self::new("judge", text, data)
    }
}

#[derive(Deserialize, Serialize)]
pub struct Attempt {
    pub main: String,
    #[serde(default)]
    pub versions: BTreeMap<String, String>,
    pub problem: Problem,
}

#[derive(Deserialize, Serialize)]
pub struct Repair {
    pub candidate: String,
    #[serde(default)]
    pub versions: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
pub struct Resolution {
    pub dir: String,
    pub main: String,
    pub versions: BTreeMap<String, String>,
    pub tree: String,
    pub conflicts: Paths,
}

#[derive(Default, Deserialize, Serialize)]
pub struct Journal {
    pub author: Option<String>,
    #[serde(default)]
    pub remote_origin: bool,
    #[serde(default)]
    pub author_version: Option<String>,
    #[serde(default)]
    pub incoming: bool,
    pub dirs: BTreeSet<String>,
    #[serde(default)]
    pub joined: BTreeSet<String>,
    #[serde(default)]
    pub waiting: BTreeSet<String>,
    #[serde(default)]
    pub waiting_paths: Paths,
    #[serde(default)]
    pub notified: BTreeSet<String>,
    #[serde(default)]
    pub tell_errors: BTreeMap<String, String>,
    pub paths: Paths,
    pub attempt: Option<Attempt>,
    pub tests: BTreeSet<Check>,
    pub renewed: i64,
    /// Holds and repair handoff are ready. An advance of this commit may still be in flight.
    pub stop: Option<String>,
    pub repair: Option<Repair>,
    pub resolution: Option<Resolution>,
}

impl Journal {
    pub fn new(park: &Park) -> Self {
        Self {
            waiting_paths: park
                .upgrade
                .iter()
                .flat_map(|u| u.targets.values().flatten())
                .cloned()
                .collect(),
            waiting: park.adapters(),
            ..Self::default()
        }
    }
}

pub fn status(git: &Git, store: &Store, client: &Client) -> Result<Value> {
    let Some(main) = git.main_commit()? else {
        return Ok(json!({"ok":true,"parks":[],"alarms":[],"held":[]}));
    };
    let history = store.history(git, &main, false)?;
    let mut parks = Vec::new();
    let mut alarms = Vec::new();
    for (id, park) in &history.parks {
        if git
            .read_ref(&format!("{}{id}", crate::history::DROPPED))?
            .is_some()
        {
            continue;
        }
        let journal = store.read::<Journal>(&format!("{id}.json"))?;
        let journal = match journal {
            Some(journal) => journal,
            None => crate::work::reconstruct(git, client, park)?,
        };
        if now() - park.since >= 86400 {
            alarms.push(json!({"kind":"park_overdue","since":park.since,
                "text":format!("停下 {id} 已超过 24 小时")}));
        }
        let mut attempt = json!(journal.attempt);
        if let Some(last) = &journal.attempt {
            attempt["version"] = json!(
                journal
                    .author
                    .as_ref()
                    .and_then(|dir| last.versions.get(dir))
            );
        }
        parks.push(json!({
            "id":id, "commit":park.commit, "parked":park.parked, "paths":journal.paths,
            "dirs":journal.dirs, "author":journal.author, "joined":journal.joined, "attempt":attempt,
            "resolution":journal.resolution, "upgrade":park.upgrade, "waiting":journal.waiting,
            "waiting_paths":journal.waiting_paths, "tell_errors":journal.tell_errors,
            "tests":journal.tests, "tell_reason":Value::Null,
        }));
    }
    let decision = store
        .read::<Value>("decision.json")?
        .filter(|last| last["main"] == main);
    Ok(json!({"ok":true,"parks":parks,"alarms":alarms,"held":[],"decision":decision}))
}
