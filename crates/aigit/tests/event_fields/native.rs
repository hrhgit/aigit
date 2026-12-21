use crate::common::Lab;
use aigit_store::{Database, Durability};
use serde_json::Value;

const EVENT: u8 = 14;
const EVENT_BY_CHANGE: u8 = 15;
const NON_MAIN: u8 = 16;
const NON_MAIN_BY_CHANGE: u8 = 17;
const QUEUE: u8 = 20;

fn open(lab: &Lab) -> Database {
    Database::open(&lab.data().join("state.db"), false).unwrap()
}

fn text_key(tag: u8, value: &str) -> Vec<u8> {
    let mut key = vec![tag];
    key.extend_from_slice(&(value.len() as u64).to_be_bytes());
    key.extend_from_slice(value.as_bytes());
    key
}

fn number_key(tag: u8, value: i64) -> Vec<u8> {
    let mut key = vec![tag];
    key.extend_from_slice(&(value ^ i64::MIN).to_be_bytes());
    key
}

fn key_end(mut key: Vec<u8>) -> Vec<u8> {
    *key.last_mut().unwrap() += 1;
    key
}

fn suffix(key: &[u8]) -> i64 {
    i64::from_be_bytes(key[key.len() - 8..].try_into().unwrap()) ^ i64::MIN
}

pub fn age_queue(lab: &Lab, id: i64, seconds: i64) {
    let db = open(lab);
    db.write(Durability::Buffered, |db| -> std::io::Result<()> {
        let key = number_key(QUEUE, id);
        let mut row: Value = serde_json::from_slice(&db.get(&key)?.unwrap()).unwrap();
        row["enqueued"] = (row["enqueued"].as_i64().unwrap() - seconds).into();
        db.put(key, serde_json::to_vec(&row).unwrap());
        Ok(())
    })
    .unwrap();
}

pub fn opened_seq(lab: &Lab, change: &str) -> i64 {
    let prefix = text_key(EVENT_BY_CHANGE, change);
    let end = key_end(prefix.clone());
    open(lab)
        .scan(&prefix..&end, false, usize::MAX)
        .unwrap()
        .into_iter()
        .find_map(|(key, value)| {
            let kind: String = serde_json::from_slice(&value).unwrap();
            (kind == "opened").then(|| suffix(&key))
        })
        .unwrap()
}

pub fn append_filler(lab: &Lab, change: &str, count: usize) {
    let db = open(lab);
    db.write(Durability::Buffered, |db| -> std::io::Result<()> {
        for _ in 0..count {
            let seq = db.next_event() as i64;
            let row = (seq, 1_i64, "version", Some(change), "{}");
            db.put(number_key(EVENT, seq), serde_json::to_vec(&row).unwrap());
            let mut scoped = text_key(EVENT_BY_CHANGE, change);
            scoped.extend_from_slice(&number_key(0, seq)[1..]);
            db.put(scoped, serde_json::to_vec("version").unwrap());
            db.put(
                number_key(NON_MAIN, seq),
                serde_json::to_vec("version").unwrap(),
            );
            let mut scoped = text_key(NON_MAIN_BY_CHANGE, change);
            scoped.extend_from_slice(&number_key(0, seq)[1..]);
            db.put(scoped, serde_json::to_vec("version").unwrap());
        }
        Ok(())
    })
    .unwrap();
}
