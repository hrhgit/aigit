//! Native-store fixtures for tests that inspect or deliberately damage kernel state.
//!
//! The helpers encode the same index key layout as the kernel.

use super::Lab;

pub fn native_db(lab: &Lab) -> aigit_store::Database {
    aigit_store::Database::open(&lab.data().join("state.db"), false).unwrap()
}

pub fn native_key(tag: u8, parts: &[NativeKeyPart<'_>]) -> Vec<u8> {
    let mut key = vec![tag];
    for part in parts {
        match part {
            NativeKeyPart::Text(value) => {
                key.extend_from_slice(&(value.len() as u64).to_be_bytes());
                key.extend_from_slice(value.as_bytes());
            }
            NativeKeyPart::Number(value) => {
                key.extend_from_slice(&(*value ^ i64::MIN).to_be_bytes());
            }
            NativeKeyPart::Raw(value) => key.extend_from_slice(value),
        }
    }
    key
}

pub fn native_key_texts(key: &[u8], count: usize) -> Vec<String> {
    let mut at = 1;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let len = u64::from_be_bytes(key[at..at + 8].try_into().unwrap()) as usize;
        at += 8;
        out.push(String::from_utf8(key[at..at + len].to_vec()).unwrap());
        at += len;
    }
    out
}

pub enum NativeKeyPart<'a> {
    Text(&'a str),
    Number(i64),
    Raw(&'a [u8]),
}

pub fn native_json(lab: &Lab, key: &[u8]) -> Option<serde_json::Value> {
    native_db(lab)
        .get(key)
        .unwrap()
        .map(|bytes| serde_json::from_slice(&bytes).unwrap())
}

pub fn native_json_rows(lab: &Lab, tag: u8) -> Vec<(Vec<u8>, serde_json::Value)> {
    native_db(lab)
        .scan(&[tag]..&[tag + 1], false, usize::MAX)
        .unwrap()
        .into_iter()
        .map(|(key, bytes)| (key, serde_json::from_slice(&bytes).unwrap()))
        .collect()
}

pub fn native_put_json(lab: &Lab, key: Vec<u8>, value: &serde_json::Value) {
    let db = native_db(lab);
    db.write(
        aigit_store::Durability::Buffered,
        |db| -> std::io::Result<()> {
            db.put(key, serde_json::to_vec(value).unwrap());
            Ok(())
        },
    )
    .unwrap();
}

pub fn native_batch_put_json(
    lab: &Lab,
    rows: impl IntoIterator<Item = (Vec<u8>, serde_json::Value)>,
) {
    let db = native_db(lab);
    db.write(
        aigit_store::Durability::Buffered,
        |db| -> std::io::Result<()> {
            for (key, value) in rows {
                db.put(key, serde_json::to_vec(&value).unwrap());
            }
            Ok(())
        },
    )
    .unwrap();
}

pub fn native_delete_key(lab: &Lab, key: Vec<u8>) {
    let db = native_db(lab);
    db.write(
        aigit_store::Durability::Buffered,
        |db| -> std::io::Result<()> {
            db.delete(key);
            Ok(())
        },
    )
    .unwrap();
}

pub fn native_delete_tag(lab: &Lab, tag: u8) {
    let db = native_db(lab);
    db.write(
        aigit_store::Durability::Buffered,
        |db| -> std::io::Result<()> {
            for (key, _) in db.scan(&[tag]..&[tag + 1], false, usize::MAX)? {
                db.delete(key);
            }
            Ok(())
        },
    )
    .unwrap();
}

pub fn native_update_rows(
    lab: &Lab,
    tag: u8,
    mut update: impl FnMut(&mut serde_json::Value) -> bool,
) {
    let db = native_db(lab);
    db.write(
        aigit_store::Durability::Buffered,
        |db| -> std::io::Result<()> {
            for (key, bytes) in db.scan(&[tag]..&[tag + 1], false, usize::MAX)? {
                let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                if update(&mut value) {
                    db.put(key, serde_json::to_vec(&value).unwrap());
                }
            }
            Ok(())
        },
    )
    .unwrap();
}

pub fn native_delete_rows(lab: &Lab, tag: u8, mut matches: impl FnMut(&serde_json::Value) -> bool) {
    let db = native_db(lab);
    db.write(
        aigit_store::Durability::Buffered,
        |db| -> std::io::Result<()> {
            for (key, bytes) in db.scan(&[tag]..&[tag + 1], false, usize::MAX)? {
                let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                if matches(&value) {
                    db.delete(key);
                }
            }
            Ok(())
        },
    )
    .unwrap();
}

pub fn native_delete_versions(lab: &Lab, commit: Option<&str>, change: Option<&str>) -> usize {
    let db = native_db(lab);
    db.write(
        aigit_store::Durability::Buffered,
        |db| -> std::io::Result<usize> {
            let mut deleted = 0;
            let mut affected = std::collections::BTreeSet::new();
            for (key, bytes) in db.scan(&[6]..&[7], false, usize::MAX)? {
                let row: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                if !commit.is_some_and(|wanted| row["commit"].as_str() == Some(wanted))
                    && !change.is_some_and(|wanted| row["change"].as_str() == Some(wanted))
                {
                    continue;
                }
                let commit = row["commit"].as_str().unwrap();
                let change = row["change"].as_str().unwrap();
                let seq = row["seq"].as_i64().unwrap();
                db.delete(key);
                db.delete(native_key(
                    7,
                    &[NativeKeyPart::Text(change), NativeKeyPart::Number(seq)],
                ));
                if let Some(head) = row["head"].as_str() {
                    db.delete(native_key(
                        5,
                        &[NativeKeyPart::Text(head), NativeKeyPart::Text(commit)],
                    ));
                }
                affected.insert(change.to_owned());
                deleted += 1;
            }

            for change in affected {
                let latest = db
                    .scan(&[6]..&[7], false, usize::MAX)?
                    .into_iter()
                    .filter_map(|(_, bytes)| {
                        serde_json::from_slice::<serde_json::Value>(&bytes).ok()
                    })
                    .filter(|row| row["change"].as_str() == Some(change.as_str()))
                    .max_by_key(|row| row["seq"].as_i64().unwrap_or_default());
                let change_key = native_key(2, &[NativeKeyPart::Raw(change.as_bytes())]);
                if let Some(bytes) = db.get(&change_key)? {
                    let mut row: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                    row["latest"] = latest
                        .as_ref()
                        .and_then(|row| row["commit"].as_str())
                        .map_or(serde_json::Value::Null, |commit| {
                            serde_json::Value::String(commit.to_owned())
                        });
                    db.put(change_key, serde_json::to_vec(&row).unwrap());
                }
                let open_key = native_key(3, &[NativeKeyPart::Raw(change.as_bytes())]);
                let was_open = db.get(&open_key)?.is_some();
                if was_open && let Some(row) = latest {
                    db.put(
                        open_key,
                        serde_json::to_vec(&serde_json::json!({
                            "change": change,
                            "version": row["commit"],
                            "seq": row["seq"],
                            "tree": row["tree"],
                            "base": row["base"],
                        }))
                        .unwrap(),
                    );
                } else {
                    db.delete(open_key);
                }
            }
            Ok(deleted)
        },
    )
    .unwrap()
}

pub fn native_delete_change(lab: &Lab, change: &str) -> usize {
    let db = native_db(lab);
    db.write(
        aigit_store::Durability::Buffered,
        |db| -> std::io::Result<usize> {
            let key = native_key(2, &[NativeKeyPart::Raw(change.as_bytes())]);
            let Some(bytes) = db.get(&key)? else {
                return Ok(0);
            };
            let row: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            if let Some(dir) = row["dir_id"].as_str() {
                db.delete(native_key(
                    4,
                    &[NativeKeyPart::Text(dir), NativeKeyPart::Text(change)],
                ));
            }
            db.delete(key);
            db.delete(native_key(3, &[NativeKeyPart::Raw(change.as_bytes())]));
            Ok(1)
        },
    )
    .unwrap()
}

pub fn native_event_max(lab: &Lab) -> i64 {
    native_json_rows(lab, 14)
        .into_iter()
        .filter_map(|(_, row)| row[0].as_i64())
        .max()
        .unwrap_or(0)
}

pub fn native_event_seq_for_entry(lab: &Lab, entry: i64) -> i64 {
    native_json_rows(lab, 14)
        .into_iter()
        .filter_map(|(_, row)| {
            let data = row[4]
                .as_str()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())?;
            (data["entry"].as_i64() == Some(entry))
                .then(|| row[0].as_i64())
                .flatten()
        })
        .max()
        .unwrap_or(i64::MAX)
}

pub fn native_durable_events(lab: &Lab) -> i64 {
    native_db(lab).watermarks().unwrap().1 as i64
}

pub fn native_clear_durable_events(lab: &Lab) {
    super::event_storage::EventStorage::open(lab).set_durable(0);
}
