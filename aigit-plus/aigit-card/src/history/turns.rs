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
enum Answer {
    Delta {
        revision: String,
        sources: BTreeMap<String, String>,
        updates: BTreeMap<String, Vec<Turn>>,
    },
    Complete {
        turns: Vec<Turn>,
    },
}

impl History {
    pub fn read(git: &Git, dir: &Path) -> Self {
        if let Some((mut turns, revision)) = query(git, dir) {
            settle(&mut turns);
            let mut history = Self {
                turns,
                revision,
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
        eprintln!("请求记录不可用，无法补全原话和回复");
        Self::default()
    }
}

fn query(git: &Git, work: &Path) -> Option<(Vec<Turn>, String)> {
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
    let known: BTreeMap<_, _> = sessions.iter().map(|(k, s)| (k, &s.revision)).collect();
    let input = serde_json::to_vec(&known).ok()?;
    let out = aigit::run(work, &["agent", "turns", "--delta", "--json"], Some(&input))?;
    if !out.status.success() {
        return None;
    }
    let answer: Answer = serde_json::from_slice(&out.stdout).ok()?;
    let (revision, sources, mut updates) = match answer {
        Answer::Complete { turns } => return Some((turns, sha256_hex(&out.stdout))),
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
    for (key, stamp) in sources {
        let cached = sessions.remove(&key);
        if let Some(rows) = updates.remove(&key) {
            let path = root.join(sha256_hex(key.as_bytes()));
            let session = Session {
                key,
                revision: stamp,
                turns: rows,
            };
            if let Ok(bytes) = serde_json::to_vec(&session) {
                let _ = fsutil::write_private_atomic(&path, &bytes, false, false);
            }
            turns.extend(session.turns);
        } else {
            turns.extend(cached.filter(|s| s.revision == stamp)?.turns);
        }
    }
    for key in sessions.keys() {
        let _ = fs::remove_file(root.join(sha256_hex(key.as_bytes())));
    }
    Some((turns, revision))
}
