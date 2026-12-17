//! Change and version records. The open index covers conflict refreshes
//! without reading titles, labels, identities or historical versions.
use super::{Connection, Index, Key};
use crate::error::Result;
use crate::names::Who;
use crate::publish::VersionSnap;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Default)]
pub(crate) struct Change {
    pub id: String,
    pub title: String,
    pub name: String,
    pub created: i64,
    pub closed: Option<i64>,
    pub close_reason: Option<String>,
    pub time: Option<i64>,
    pub machine: Option<String>,
    pub path: Option<String>,
    pub dir_id: Option<String>,
    pub git_dir: Option<String>,
    pub attached: bool,
    pub latest: Option<String>,
    pub first_base: Option<String>,
}

impl Change {
    pub fn key(id: &str) -> Key {
        // A hexadecimal ID is also searched by arbitrary prefix.
        Index::Change.key().raw(id.as_bytes())
    }

    pub fn get(db: &Connection, id: &str) -> Result<Option<Self>> {
        Self::key(id).get(db)
    }

    pub fn save(&self, db: &Connection, previous_dir: Option<&str>) -> Result<()> {
        if previous_dir != self.dir_id.as_deref() {
            if let Some(old) = previous_dir {
                Index::Dir.text(old).text(&self.id).delete(db);
            }
            if let Some(dir) = self.dir_id.as_deref() {
                Index::Dir.text(dir).text(&self.id).put(db, &self.id)?;
            }
        }
        Self::key(&self.id).put(db, self)
    }

    pub fn reopen(db: &Connection, id: &str) -> Result<bool> {
        let Some(mut change) = Self::get(db, id)? else {
            return Ok(false);
        };
        if change.closed.is_none() || change.close_reason.as_deref() != Some("landed") {
            return Ok(false);
        }
        change.closed = None;
        change.close_reason = None;
        change.save(db, change.dir_id.as_deref())?;
        if let Some(latest) = Version::latest(db, id)? {
            latest.index_open(db)?;
        }
        Ok(true)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Version {
    pub commit: String,
    pub change: String,
    pub seq: i64,
    pub tree: String,
    pub base: String,
    pub who: Who,
    pub title: String,
    pub labels: String,
    pub created: i64,
    pub head: Option<String>,
}

impl Version {
    pub fn get(db: &Connection, commit: &str) -> Result<Option<Self>> {
        Index::Version.text(commit).get(db)
    }

    pub fn latest(db: &Connection, change: &str) -> Result<Option<Self>> {
        db.read(|db| {
            let Some(sha) = Change::get(db, change)?.and_then(|c| c.latest) else {
                return Ok(None);
            };
            Self::get(db, &sha)
        })
    }

    pub fn snapshot(&self) -> VersionSnap {
        VersionSnap {
            change: self.change.clone(),
            version: self.commit.clone(),
            seq: self.seq,
            tree: self.tree.clone(),
            base: self.base.clone(),
        }
    }

    fn index_open(&self, db: &Connection) -> Result<()> {
        Index::Open
            .key()
            .raw(self.change.as_bytes())
            .put(db, &self.snapshot())
    }

    pub fn insert(&self, db: &Connection) -> Result<()> {
        Index::ByChange
            .text(&self.change)
            .number(self.seq)
            .put(db, &self.commit)?;
        self.index_open(db)?;
        self.save(db)
    }

    fn save(&self, db: &Connection) -> Result<()> {
        if let Some(head) = &self.head {
            Index::Head
                .text(head)
                .text(&self.commit)
                .put(db, &self.change)?;
        }
        Index::Version.text(&self.commit).put(db, self)
    }

    pub fn set_head(&mut self, db: &Connection, head: &str) -> Result<()> {
        if let Some(old) = self.head.replace(head.to_owned()) {
            Index::Head.text(&old).text(&self.commit).delete(db);
        }
        self.save(db)
    }
}
