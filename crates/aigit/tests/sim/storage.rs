//! Kernel storage inspection and fault fixtures for the randomized scenarios.

use crate::common::Lab;
pub use crate::common::{
    native_delete_change as delete_change, native_delete_versions as delete_versions,
    native_durable_events as durable_events,
};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionRow {
    pub commit: String,
    pub change: String,
    pub seq: i64,
    pub tree: String,
    pub base: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LandingRow {
    pub main_commit: String,
    pub change: String,
    pub version: String,
    pub reverted_by: Option<String>,
    pub step_no: i64,
    pub batch_ord: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeRow {
    pub id: String,
    pub state: String,
    pub close_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueRow {
    pub id: i64,
    pub change: String,
    pub version: String,
    pub state: String,
    pub reason: String,
    pub candidate: Option<String>,
    pub main: Option<String>,
    pub attempts: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventRow {
    pub seq: i64,
    pub kind: String,
    pub change: Option<String>,
    pub data: String,
}

fn rows(lab: &Lab, tag: u8) -> Vec<(Vec<u8>, Value)> {
    crate::common::native_json_rows(lab, tag)
}

fn signed_suffix(key: &[u8]) -> i64 {
    i64::from_be_bytes(key[key.len() - 8..].try_into().unwrap()) ^ i64::MIN
}

fn text_key(tag: u8, value: &str) -> Vec<u8> {
    crate::common::native_key(tag, &[crate::common::NativeKeyPart::Text(value)])
}

fn num_key(tag: u8, value: i64) -> Vec<u8> {
    crate::common::native_key(tag, &[crate::common::NativeKeyPart::Number(value)])
}

fn text_num_key(tag: u8, text: &str, number: i64) -> Vec<u8> {
    crate::common::native_key(
        tag,
        &[
            crate::common::NativeKeyPart::Text(text),
            crate::common::NativeKeyPart::Number(number),
        ],
    )
}

fn text_text_num_num_key(tag: u8, a: &str, b: &str, x: i64, y: i64) -> Vec<u8> {
    crate::common::native_key(
        tag,
        &[
            crate::common::NativeKeyPart::Text(a),
            crate::common::NativeKeyPart::Text(b),
            crate::common::NativeKeyPart::Number(x),
            crate::common::NativeKeyPart::Number(y),
        ],
    )
}

fn text_num_num_key(tag: u8, text: &str, x: i64, y: i64) -> Vec<u8> {
    crate::common::native_key(
        tag,
        &[
            crate::common::NativeKeyPart::Text(text),
            crate::common::NativeKeyPart::Number(x),
            crate::common::NativeKeyPart::Number(y),
        ],
    )
}

fn num_num_key(tag: u8, x: i64, y: i64) -> Vec<u8> {
    crate::common::native_key(
        tag,
        &[
            crate::common::NativeKeyPart::Number(x),
            crate::common::NativeKeyPart::Number(y),
        ],
    )
}

fn num_text_key(tag: u8, x: i64, text: &str) -> Vec<u8> {
    crate::common::native_key(
        tag,
        &[
            crate::common::NativeKeyPart::Number(x),
            crate::common::NativeKeyPart::Text(text),
        ],
    )
}

fn meta_number(db: &aigit_store::Database, key: &str) -> i64 {
    db.get(&text_key(1, key))
        .unwrap()
        .and_then(|bytes| serde_json::from_slice::<i64>(&bytes).ok())
        .unwrap_or(0)
}

fn put_meta_number(db: &aigit_store::Database, key: &str, value: i64) {
    db.put(text_key(1, key), serde_json::to_vec(&value).unwrap());
}

pub fn versions(lab: &Lab) -> Vec<VersionRow> {
    let mut out: Vec<_> = rows(lab, 6)
        .into_iter()
        .map(|(_, row)| VersionRow {
            commit: row["commit"].as_str().unwrap_or_default().to_string(),
            change: row["change"].as_str().unwrap_or_default().to_string(),
            seq: row["seq"].as_i64().unwrap_or_default(),
            tree: row["tree"].as_str().unwrap_or_default().to_string(),
            base: row["base"].as_str().unwrap_or_default().to_string(),
        })
        .collect();
    out.sort_by(|a, b| (&a.change, a.seq, &a.commit).cmp(&(&b.change, b.seq, &b.commit)));
    out
}

pub fn landings(lab: &Lab) -> Vec<LandingRow> {
    let mut out: Vec<_> = rows(lab, 10)
        .into_iter()
        .filter_map(|(_, value)| {
            let row = value.get("row")?;
            Some(LandingRow {
                main_commit: row["main_commit"].as_str()?.to_string(),
                change: row["change_id"].as_str()?.to_string(),
                version: row["version"].as_str()?.to_string(),
                reverted_by: row["reverted_by"].as_str().map(str::to_string),
                step_no: row["step_no"].as_i64().unwrap_or_default(),
                batch_ord: row["batch_ord"].as_i64().unwrap_or_default(),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        (a.step_no, a.batch_ord, &a.main_commit).cmp(&(b.step_no, b.batch_ord, &b.main_commit))
    });
    out
}

pub fn changes(lab: &Lab) -> Vec<ChangeRow> {
    let mut out: Vec<_> = rows(lab, 2)
        .into_iter()
        .filter_map(|(_, row)| {
            let id = row["id"].as_str()?.to_string();
            let closed = !row["closed"].is_null();
            Some(ChangeRow {
                id,
                state: if closed { "closed" } else { "open" }.to_string(),
                close_reason: row["close_reason"].as_str().map(str::to_string),
            })
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub fn queue(lab: &Lab) -> Vec<QueueRow> {
    let mut out: Vec<_> = rows(lab, 20)
        .into_iter()
        .filter_map(|(_, row)| {
            Some(QueueRow {
                id: row["entry"].as_i64()?,
                change: row["change_id"].as_str().unwrap_or_default().to_string(),
                version: row["version"].as_str().unwrap_or_default().to_string(),
                state: row["outcome"].as_str().unwrap_or("active").to_string(),
                reason: row["reason"].as_str().unwrap_or_default().to_string(),
                candidate: row["candidate"].as_str().map(str::to_string),
                main: row["main"].as_str().map(str::to_string),
                attempts: row["attempts"].as_i64().unwrap_or_default(),
            })
        })
        .collect();
    out.sort_by_key(|row| row.id);
    out
}

pub fn events(lab: &Lab) -> Vec<EventRow> {
    let mut out: Vec<_> = rows(lab, 14)
        .into_iter()
        .filter_map(|(_, row)| {
            Some(EventRow {
                seq: row[0].as_i64()?,
                kind: row[2].as_str()?.to_string(),
                change: row[3].as_str().map(str::to_string),
                data: row[4].as_str().unwrap_or_default().to_string(),
            })
        })
        .collect();
    out.sort_by_key(|row| row.seq);
    out
}

pub fn meta(lab: &Lab, key: &str) -> Option<String> {
    crate::common::native_json(lab, &text_key(1, key))
        .and_then(|value| value.as_str().map(str::to_string))
}

fn native_write(lab: &Lab, f: impl FnOnce(&aigit_store::Database)) {
    let db = crate::common::native_db(lab);
    db.write(
        aigit_store::Durability::Buffered,
        |db| -> std::io::Result<()> {
            f(db);
            Ok(())
        },
    )
    .unwrap();
}

fn remove_event_indexes(db: &aigit_store::Database, key: &[u8], row: &Value) {
    let seq = signed_suffix(key);
    let kind = row[2].as_str().unwrap_or_default();
    let change = row[3].as_str().unwrap_or_default();
    db.delete(num_key(14, seq));
    db.delete(text_num_key(15, change, seq));
    if kind != "main_advanced" {
        db.delete(num_key(16, seq));
        db.delete(text_num_key(17, change, seq));
    }
    if kind == "opened" {
        db.delete(text_key(18, change));
    }
    if kind == "candidate"
        && let Ok(data) = serde_json::from_str::<Value>(row[4].as_str().unwrap_or("{}"))
        && let Some(candidate) = data["candidate"].as_str()
    {
        db.delete(crate::common::native_key(
            19,
            &[
                crate::common::NativeKeyPart::Text(change),
                crate::common::NativeKeyPart::Text(candidate),
            ],
        ));
    }
}

pub fn rewind_main(lab: &Lab, tip: &str, parent: &str, durable: i64) {
    native_write(lab, |db| {
        let meta_key = text_key(1, "last_main");
        db.put(meta_key, serde_json::to_vec(parent).unwrap());
        for (key, bytes) in db.scan(&[10]..&[11], false, usize::MAX).unwrap() {
            let mut value: Value = serde_json::from_slice(&bytes).unwrap();
            let row = &mut value["row"];
            if row["main_commit"].as_str() == Some(tip) {
                let commit = row["main_commit"].as_str().unwrap();
                let change = row["change_id"].as_str().unwrap();
                let version = row["version"].as_str().unwrap();
                let step = row["step_no"].as_i64().unwrap();
                let ord = row["batch_ord"].as_i64().unwrap();
                db.delete(text_num_num_key(11, change, step, ord));
                db.delete(text_text_num_num_key(35, change, version, step, ord));
                db.delete(num_num_key(12, step, ord));
                db.delete(text_key(8, commit));
                db.delete(num_text_key(9, step, commit));
                if let Some(reverted_step) = row["reverted_step"].as_i64() {
                    db.delete(num_text_key(13, reverted_step, commit));
                }
                db.delete(key);
            } else if row["reverted_by"].as_str() == Some(tip) {
                if let Some(reverted_step) = row["reverted_step"].as_i64() {
                    db.delete(num_text_key(
                        13,
                        reverted_step,
                        row["main_commit"].as_str().unwrap(),
                    ));
                }
                row["reverted_by"] = Value::Null;
                row["reverted_step"] = Value::Null;
                row["reverted_ord"] = Value::Null;
                db.put(key, serde_json::to_vec(&value).unwrap());
            }
        }
        for (key, bytes) in db.scan(&[20]..&[21], false, usize::MAX).unwrap() {
            let mut value: Value = serde_json::from_slice(&bytes).unwrap();
            if value["candidate"].as_str() == Some(tip)
                && value["outcome"].as_str() == Some("landed")
            {
                let id = value["entry"].as_i64().unwrap();
                if value["kind"].as_str() == Some("land") {
                    db.delete(crate::common::native_key(
                        22,
                        &[
                            crate::common::NativeKeyPart::Text(
                                value["change_id"].as_str().unwrap(),
                            ),
                            crate::common::NativeKeyPart::Text(value["version"].as_str().unwrap()),
                            crate::common::NativeKeyPart::Number(id),
                        ],
                    ));
                }
                value["outcome"] = Value::Null;
                value["ended"] = Value::Null;
                db.put(num_key(21, id), serde_json::to_vec(&id).unwrap());
                db.put(key, serde_json::to_vec(&value).unwrap());
                let active = meta_number(db, "active");
                put_meta_number(db, "active", active + 1);
            }
        }
        for (key, bytes) in db.scan(&[14]..&[15], false, usize::MAX).unwrap() {
            if signed_suffix(&key) > durable {
                let value: Value = serde_json::from_slice(&bytes).unwrap();
                remove_event_indexes(db, &key, &value);
            }
        }
    });
}

pub fn inject_unflushed_event_and_drop(lab: &Lab, durable: i64) -> usize {
    let mut dropped = 0;
    native_write(lab, |db| {
        let seq = db.next_event() as i64;
        let row = json!([seq, 0, "version", Value::Null, "{}"]);
        db.put(num_key(14, seq), serde_json::to_vec(&row).unwrap());
        db.put(num_key(16, seq), serde_json::to_vec("version").unwrap());
        for (key, bytes) in db.scan(&[14]..&[15], false, usize::MAX).unwrap() {
            if signed_suffix(&key) > durable {
                let value: Value = serde_json::from_slice(&bytes).unwrap();
                remove_event_indexes(db, &key, &value);
                dropped += 1;
            }
        }
    });
    dropped
}
