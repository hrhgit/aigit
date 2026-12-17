//! Each secondary index is a sorted prefix in the same tree. Length
//! prefixes delimit arbitrary text. Numeric suffixes sort in signed order.
use super::Connection;
use crate::error::Result;
use aigit_store::Record;
use serde::{Serialize, de::DeserializeOwned};

#[repr(u8)]
#[derive(Clone, Copy)]
pub(crate) enum Index {
    Meta = 1,
    Change,
    Open,
    Dir,
    Head,
    Version,
    ByChange,
    Position,
    Step,
    Landing,
    LandingByChange,
    LandingByStep,
    RevertedAt,
    Event,
    EventByChange,
    NonMain,
    NonMainByChange,
    Opened,
    CandidateEvent,
    Queue,
    Active,
    Land,
    Candidate,
    Revert,
    Rollback,
    Verdict,
    Conflict,
    ConflictByOther,
    Stale,
    Merge,
    Diff,
    MergeAge,
    DiffAge,
    LastLand,
    LandingByVersion,
}

#[derive(Clone)]
pub(crate) struct Key(Vec<u8>);

impl Index {
    pub fn key(self) -> Key {
        Key(vec![self as u8])
    }

    pub fn text(self, value: &str) -> Key {
        self.key().text(value)
    }

    pub fn number(self, value: i64) -> Key {
        self.key().number(value)
    }
}

impl Key {
    pub fn raw(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }

    pub fn text(self, value: &str) -> Self {
        self.raw(&(value.len() as u64).to_be_bytes())
            .raw(value.as_bytes())
    }

    pub fn number(self, value: i64) -> Self {
        self.raw(&(value ^ i64::MIN).to_be_bytes())
    }

    pub fn get<T: DeserializeOwned>(&self, db: &Connection) -> Result<Option<T>> {
        db.get(&self.0)?.map(|v| decode(&v)).transpose()
    }

    pub fn required<T: DeserializeOwned>(&self, db: &Connection) -> Result<T> {
        self.get(db)?
            .ok_or_else(|| crate::error::Error::new("db", "索引指向的记录不存在"))
    }

    pub fn put(self, db: &Connection, value: &(impl Serialize + ?Sized)) -> Result<()> {
        db.put(self.0, serde_json::to_vec(value)?);
        Ok(())
    }

    pub fn delete(self, db: &Connection) {
        db.delete(self.0);
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    fn end(&self) -> Vec<u8> {
        let mut end = self.0.clone();
        while end.last() == Some(&255) {
            end.pop();
        }
        *end.last_mut().unwrap() += 1;
        end
    }

    pub fn scan(&self, db: &Connection, reverse: bool, limit: usize) -> Result<Vec<Record>> {
        Ok(db.scan(&self.0..&self.end(), reverse, limit)?)
    }

    /// Keys with numeric component in (after, through], including all
    /// trailing components. Increment the byte prefix to include i64::MAX.
    pub fn between(
        &self,
        db: &Connection,
        after: i64,
        through: i64,
        limit: usize,
    ) -> Result<Vec<Record>> {
        let start = self.clone().number(after).end();
        let end = self.clone().number(through).end();
        Ok(db.scan(&start..&end, false, limit)?)
    }

    pub fn values<T: DeserializeOwned>(
        &self,
        db: &Connection,
        reverse: bool,
        limit: usize,
    ) -> Result<Vec<T>> {
        self.scan(db, reverse, limit)?
            .into_iter()
            .map(|(_, v)| decode(&v))
            .collect()
    }

    pub fn all<T: DeserializeOwned>(&self, db: &Connection) -> Result<Vec<T>> {
        self.values(db, false, usize::MAX)
    }

    pub fn exists(&self, db: &Connection) -> Result<bool> {
        Ok(!self.scan(db, false, 1)?.is_empty())
    }

    pub fn clear(self, db: &Connection) -> Result<()> {
        for (key, _) in self.scan(db, false, usize::MAX)? {
            db.delete(key);
        }
        Ok(())
    }
}

pub(crate) fn decode<T: DeserializeOwned>(value: &[u8]) -> Result<T> {
    Ok(serde_json::from_slice(value)?)
}

pub(crate) fn suffix(key: &[u8]) -> i64 {
    i64::from_be_bytes(key[key.len() - 8..].try_into().unwrap()) ^ i64::MIN
}
