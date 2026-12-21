use crate::common::{Lab, event_storage::EventStorage};
use aigit_store::{Database, Durability};

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

const EVENT: u8 = 14;
const EVENT_BY_CHANGE: u8 = 15;
const NON_MAIN: u8 = 16;
const NON_MAIN_BY_CHANGE: u8 = 17;

pub fn append_many(lab: &Lab, events: &[(String, Option<String>, String)], sync: bool) -> Vec<i64> {
    let db = Database::open(&lab.data().join("state.db"), false).unwrap();
    let mut sequences = Vec::with_capacity(events.len());
    let durability = if sync {
        Durability::Sync
    } else {
        Durability::Buffered
    };
    db.write(durability, |db| -> std::io::Result<()> {
        for (kind, change, data) in events {
            let seq = db.next_event() as i64;
            let time = now();
            let row = (seq, time, kind, change, data);
            db.put(number_key(EVENT, seq), serde_json::to_vec(&row).unwrap());

            let id = change.as_deref().unwrap_or("");
            let mut scoped = text_key(EVENT_BY_CHANGE, id);
            scoped.extend_from_slice(&number_key(0, seq)[1..]);
            db.put(scoped, serde_json::to_vec(kind).unwrap());
            if kind != "main_advanced" {
                db.put(number_key(NON_MAIN, seq), serde_json::to_vec(kind).unwrap());
                let mut scoped = text_key(NON_MAIN_BY_CHANGE, id);
                scoped.extend_from_slice(&number_key(0, seq)[1..]);
                db.put(scoped, serde_json::to_vec(kind).unwrap());
            }
            sequences.push(seq);
        }
        Ok(())
    })
    .unwrap();
    sequences
}

pub fn durable(lab: &Lab) -> i64 {
    EventStorage::open(lab).durable()
}

fn number_key(tag: u8, value: i64) -> Vec<u8> {
    let mut key = vec![tag];
    key.extend_from_slice(&(value ^ i64::MIN).to_be_bytes());
    key
}

fn text_key(tag: u8, value: &str) -> Vec<u8> {
    let mut key = vec![tag];
    key.extend_from_slice(&(value.len() as u64).to_be_bytes());
    key.extend_from_slice(value.as_bytes());
    key
}
