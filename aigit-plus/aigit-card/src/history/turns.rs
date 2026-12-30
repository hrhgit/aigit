//! Each session has an independent cursor and private derived data. Keep them in
//! the same atomic file so concurrent Card commands can never pair a new cursor
//! with old replies. A removed or unreadable file is just a cache miss.
use super::{History, Turn, settle};
use aigit_plugin_kit::{aigit, fsutil, git::Git, hash::sha256_hex};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Serialize, Deserialize)]
struct Session {
    key: String,
    revision: String,
    turns: Vec<Turn>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Answer {
    Delta {
        revision: String,
        sources: BTreeMap<String, String>,
        updates: BTreeMap<String, Vec<Turn>>,
    },
    Complete {
        turns: Vec<Turn>,
    },
}

type Sources = BTreeMap<String, String>;

impl Answer {
    pub fn fetch(work: &Path, known: &Sources) -> Option<Self> {
        let input = serde_json::to_vec(known).ok()?;
        let out = aigit::run(work, &["agent", "turns", "--delta", "--json"], Some(&input))?;
        if !out.status.success() {
            return None;
        }
        serde_json::from_slice(&out.stdout).ok()
    }

    pub fn unchanged(&self, revision: &str) -> bool {
        matches!(self, Self::Delta {revision: current, updates, ..} if current == revision && updates.is_empty())
    }
}

impl History {
    pub fn read(git: &Git, dir: &Path) -> Self {
        Self::from_sessions(git, dir, None)
    }

    pub fn from_sessions(git: &Git, dir: &Path, answer: Option<Answer>) -> Self {
        if let Some((mut turns, revision, sources)) = query(git, dir, answer) {
            settle(&mut turns);
            let mut history = Self {
                turns,
                revision,
                sources,
                available: true,
                ..Self::default()
            };
            for (i, turn) in history.turns.iter().enumerate() {
                history
                    .by_session
                    .entry(turn.identity())
                    .or_default()
                    .push(i);
                history.by_dir.entry(turn.dir.clone()).or_default().push(i);
            }
            return history;
        }
        Self::unavailable()
    }

    pub fn unavailable() -> Self {
        aigit_plugin_kit::warn!("请求记录不可用，无法补全原话和回复");
        Self::default()
    }
}

fn query(git: &Git, work: &Path, answer: Option<Answer>) -> Option<(Vec<Turn>, String, Sources)> {
    let root = git.data_dir.join("card/cache/turns");
    let mut sessions = BTreeMap::new();
    if let Ok(files) = fs::read_dir(&root) {
        for entry in files.flatten() {
            let path = entry.path();
            if path.extension().is_some() {
                continue;
            }
            if let Ok(bytes) = fs::read(&path)
                && let Ok(session) = serde_json::from_slice::<Session>(&bytes)
                && path == root.join(sha256_hex(session.key.as_bytes()))
            {
                sessions.insert(session.key.clone(), session);
            }
        }
    }
    // A previous listing can outlive a deleted cache or a concurrent replacement.
    // Request only the groups missing from the actual cache in this case.
    let known = || {
        sessions
            .iter()
            .map(|(k, s)| (k.clone(), s.revision.clone()))
            .collect()
    };
    let answer = match answer {
        Some(Answer::Delta {
            sources, updates, ..
        }) if sources.iter().any(|(k, v)| {
            !updates.contains_key(k) && sessions.get(k).is_none_or(|s| s.revision != *v)
        }) =>
        {
            Answer::fetch(work, &known())?
        }
        Some(answer) => answer,
        None => Answer::fetch(work, &known())?,
    };
    let (revision, sources, mut updates) = match answer {
        Answer::Complete { turns } => {
            let revision = sha256_hex(&serde_json::to_vec(&turns).ok()?);
            return Some((turns, revision, Sources::new()));
        }
        Answer::Delta {
            revision,
            sources,
            updates,
        } => (revision, sources, updates),
    };
    if !updates.is_empty() {
        let _ = fs::create_dir_all(&root);
    }
    let mut turns = Vec::new();
    for (key, stamp) in &sources {
        let cached = sessions.remove(key);
        if let Some(rows) = updates.remove(key) {
            let path = root.join(sha256_hex(key.as_bytes()));
            let session = Session {
                key: key.clone(),
                revision: stamp.clone(),
                turns: rows,
            };
            if let Ok(bytes) = serde_json::to_vec(&session) {
                let _ = fsutil::write_private_atomic(&path, &bytes, false, false);
            }
            turns.extend(session.turns);
        } else {
            turns.extend(cached.filter(|s| s.revision == *stamp)?.turns);
        }
    }
    for key in sessions.keys() {
        let _ = fs::remove_file(root.join(sha256_hex(key.as_bytes())));
    }
    Some((turns, revision, sources))
}
