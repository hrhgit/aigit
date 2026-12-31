//! Kernel indexes backed by aigit-store. Each read snapshot uses one root.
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

pub(crate) fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}
pub(crate) use versions::{Change, Version};

fn connect(dir: &Path, create: bool) -> Result<Connection> {
    let path = dir.join("state.db");
    let session = crate::platform::store_session(&path);
    let db = Connection::open_in_session(&path, create, session).map_err(|e| {
        if e.get_ref()
            .is_some_and(|cause| cause.is::<aigit_store::UnsupportedFormat>())
        {
            Error::new(
                "format",
                "这个中心使用了其他存储格式，本次构建使用 AIGITDB2",
            )
        } else if e.kind() == std::io::ErrorKind::InvalidData {
            Error::new("db", format!("{} {e}，已保留原文件", path.display()))
        } else {
            e.into()
        }
    })?;
    if let Some((published, kept)) = db.recovered_tail() {
        if published == kept {
            eprintln!("{} 已清理第 {kept} 字节之后未发布的数据", path.display());
        } else {
            eprintln!(
                "{} 尾部不完整，日志从 {published} 字节退回到 {kept} 字节",
                path.display()
            );
        }
    }
    Ok(db)
}

pub(super) fn check_existing_db_format(dir: &Path) -> Result<()> {
    // `init` may have been interrupted immediately after creating the file.
    // An empty file has no format to reject and `Connection::open(..., true)`
    // will write the native header before the store is used.
    if dir.join("state.db").metadata()?.len() == 0 {
        return Ok(());
    }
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

    /// Sync visible events before a command hands out their sequence numbers.
    pub(crate) fn ensure_events_durable(&self) -> Result<()> {
        // Another reader may advance the durable watermark before this sync.
        crate::platform::test_pause("durable_checked");
        self.flush_events()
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
