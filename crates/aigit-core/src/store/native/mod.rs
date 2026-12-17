//! Kernel indexes backed by aigit-store. Compiled in place of the SQLite
//! adapter for experimental builds. All rows in a request share one root.
mod keys;
mod versions;

use super::{Connection, Store};
use crate::error::{Error, Result};
use aigit_store::Durability;
pub(crate) use keys::{Index, Key, decode, suffix};
use serde_json::Value;
use std::path::Path;

pub(crate) fn parsed(text: String) -> Value {
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

pub(crate) fn event(db: &Connection, kind: &str, change: Option<&str>, data: Value) -> Result<i64> {
    append_event(db, crate::platform::now(), kind, change, &data)
}

pub(crate) fn one<T>(_db: &Connection, _sql: &str, _params: impl Sized) -> Result<Option<T>> {
    Err(Error::new("unsupported", "Native 后端不接受 SQL 查询"))
}

pub(crate) fn row<T>(_db: &Connection, _sql: &str, _params: impl Sized) -> Result<Option<T>> {
    Err(Error::new("unsupported", "Native 后端不接受 SQL 查询"))
}

pub(crate) fn rows<T>(_db: &Connection, _sql: &str, _params: impl Sized) -> Result<Vec<T>> {
    Err(Error::new("unsupported", "Native 后端不接受 SQL 查询"))
}

pub(crate) fn column<T>(_db: &Connection, _sql: &str, _params: impl Sized) -> Result<Vec<T>> {
    Err(Error::new("unsupported", "Native 后端不接受 SQL 查询"))
}

pub(crate) fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}
pub(crate) use versions::{Change, Version};

pub(crate) struct WalCheckpointDefer;

fn connect(dir: &Path, create: bool) -> Result<Connection> {
    Connection::open(&dir.join("state.db"), create).map_err(|e| {
        if e.kind() == std::io::ErrorKind::InvalidData {
            Error::new(
                "format",
                "这个中心使用了其他存储格式，本次构建使用 AIGITDB1",
            )
        } else {
            e.into()
        }
    })
}

pub(super) fn check_existing_db_format(dir: &Path) -> Result<()> {
    open(dir).map(drop)
}

pub(super) fn init(dir: &Path) -> Result<Connection> {
    connect(dir, true)
}

pub(super) fn open(dir: &Path) -> Result<Connection> {
    connect(dir, false)
}

impl Store {
    pub(crate) fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.db.write(Durability::Buffered, f)
    }

    pub(crate) fn write_durable<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.db.write(Durability::Sync, f)
    }

    pub(crate) fn ensure_events_durable(&self) -> Result<()> {
        self.flush_events()
    }

    pub(crate) fn defer_wal_checkpoint(&self) -> Result<WalCheckpointDefer> {
        Ok(WalCheckpointDefer)
    }

    pub(crate) fn read_snapshot<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.db.read(f)
    }

    pub(crate) fn event_watermarks_in(db: &Connection) -> Result<(i64, i64)> {
        let (latest, durable) = db.watermarks()?;
        Ok((latest as i64, durable as i64))
    }

    pub(super) fn flush_events(&self) -> Result<()> {
        Ok(self.db.sync_events()?)
    }

    pub(crate) fn main_summary(&self) -> Result<(i64, i64, i64, String)> {
        let machine = self.machine_id()?;
        self.read_snapshot(|db| {
            let (latest, durable) = Self::event_watermarks_in(db)?;
            let count = Index::Meta.text("active").get(db)?.unwrap_or(0);
            Ok((latest, count, durable, machine))
        })
    }
}

pub(crate) fn meta_get(db: &Connection, key: &str) -> Result<Option<String>> {
    Index::Meta.text(key).get(db)
}

pub(crate) fn meta_set(db: &Connection, key: &str, value: &str) -> Result<()> {
    Index::Meta.text(key).put(db, value)
}

pub(crate) fn meta_new(db: &Connection, key: &str, value: &str) -> Result<bool> {
    if meta_get(db, key)?.is_some() {
        return Ok(false);
    }
    meta_set(db, key, value)?;
    Ok(true)
}

pub(crate) fn increment(db: &Connection, name: &str, delta: i64) -> Result<i64> {
    let key = Index::Meta.text(name);
    let count = key.get::<i64>(db)?.unwrap_or(0) + delta;
    key.put(db, &count)?;
    Ok(count)
}

pub(crate) fn mark_stale(db: &Connection, change: &str) -> Result<()> {
    let generation = increment(db, "refresh", 1)?;
    Index::Stale.text(change).put(db, &(change, generation))
}

/// Sequence and secondary keys are allocated in the write transaction.
/// Filtering out main advances can skip those records entirely.
pub(crate) fn append_event(
    db: &Connection,
    time: i64,
    kind: &str,
    change: Option<&str>,
    data: &Value,
) -> Result<i64> {
    let seq = db.next_event() as i64;
    let id = change.unwrap_or_default();
    Index::Event
        .number(seq)
        .put(db, &(seq, time, kind, change, data.to_string()))?;
    Index::EventByChange.text(id).number(seq).put(db, kind)?;
    if kind != "main_advanced" {
        Index::NonMain.number(seq).put(db, kind)?;
        Index::NonMainByChange.text(id).number(seq).put(db, kind)?;
    }
    if kind == "opened" {
        Index::Opened.text(id).put(db, &seq)?;
    }
    if kind == "candidate"
        && let Some(candidate) = data["candidate"].as_str()
    {
        Index::CandidateEvent
            .text(id)
            .text(candidate)
            .put(db, &seq)?;
    }
    Ok(seq)
}
