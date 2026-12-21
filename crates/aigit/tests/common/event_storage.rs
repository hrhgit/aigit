//! Passive kernel database observations and event durability fixtures.
use super::Lab;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::PathBuf,
};

// The mutable words in the Native journal header, as defined by aigit-store.
const JOURNAL_END_OFFSET: u64 = 8;
const DURABLE_OFFSET: u64 = 16;

pub struct EventStorage {
    path: PathBuf,
}

impl EventStorage {
    pub fn open(lab: &Lab) -> Self {
        Self {
            path: lab.data().join("state.db"),
        }
    }

    /// Compare the journal's published length and durable sequence before and
    /// after an otherwise idle command.
    pub fn data_version(&self) -> [u8; 16] {
        let mut file = File::open(&self.path).unwrap();
        file.seek(SeekFrom::Start(JOURNAL_END_OFFSET)).unwrap();
        let mut words = [0; 16];
        file.read_exact(&mut words).unwrap();
        words
    }

    /// (Highest visible event sequence, highest durable event sequence).
    pub fn watermarks(&self) -> (i64, i64) {
        let (newest, durable) = self.db().watermarks().unwrap();
        (newest as i64, durable as i64)
    }

    pub fn durable(&self) -> i64 {
        self.watermarks().1
    }

    /// Simulate already visible events that have yet to reach durable storage.
    /// Use only while the lab has no other writers.
    pub fn set_durable(&self, seq: i64) {
        let mut file = File::options().write(true).open(&self.path).unwrap();
        file.seek(SeekFrom::Start(DURABLE_OFFSET)).unwrap();
        file.write_all(&u64::try_from(seq).unwrap().to_ne_bytes())
            .unwrap();
        file.sync_data().unwrap();
    }

    pub fn latest_event_seq(&self, kind: &str) -> Option<i64> {
        const EVENT: u8 = 14;
        self.db()
            .scan(&[EVENT]..&[EVENT + 1], true, usize::MAX)
            .unwrap()
            .into_iter()
            .find_map(|(_, value)| {
                let row: serde_json::Value = serde_json::from_slice(&value).unwrap();
                (row[2] == kind).then(|| row[0].as_i64().unwrap())
            })
    }

    fn db(&self) -> aigit_store::Database {
        aigit_store::Database::open(&self.path, false).unwrap()
    }
}
