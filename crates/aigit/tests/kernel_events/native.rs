use crate::common::Lab;
use aigit_store::{Database, Durability};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

const EVENT: u8 = 14;
const EVENT_BY_CHANGE: u8 = 15;
const NON_MAIN: u8 = 16;
const NON_MAIN_BY_CHANGE: u8 = 17;

pub struct VersionWatcher(File);

impl VersionWatcher {
    pub fn new(lab: &Lab) -> Self {
        Self(File::open(lab.data().join("state.db")).unwrap())
    }

    pub fn current(&self) -> u64 {
        let mut file = self.0.try_clone().unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut header = [0; 16];
        file.read_exact(&mut header).unwrap();
        u64::from_le_bytes(header[8..16].try_into().unwrap())
    }
}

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
            let time = super::unix_now();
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

pub fn seed_events(lab: &Lab, n: usize) -> (i64, i64) {
    let low = durable(lab);
    let notes = vec![("note".to_string(), None, "{}".to_string()); n];
    let sequences = append_many(lab, &notes, false);
    (low, sequences.last().copied().unwrap_or(low))
}

pub fn durable(lab: &Lab) -> i64 {
    let db = Database::open(&lab.data().join("state.db"), false).unwrap();
    db.watermarks().unwrap().1 as i64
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
