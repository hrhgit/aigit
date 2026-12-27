//! Executable design model. One local store, immutable versions, explicit delivery receipts.
//! Only the exchange test knows about Git. All file I/O belongs to the caller.
use aigit_store::{Database, Durability};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

pub type Files = BTreeMap<String, Vec<u8>>;
pub type Id = u64;
pub type Result<T> = std::result::Result<T, Error>;
const EMPTY: Id = 0;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Format(#[from] serde_json::Error),
    #[error("missing or damaged record {0}")]
    Corrupt(String),
    #[error("workspace advanced")]
    Changed,
    #[error("workspace differs from the proposed version")]
    Incomplete,
    #[error("conflicting changes to {0}")]
    Conflict(String),
    #[error("wrong kind of version {0}")]
    WrongKind(Id),
}

#[derive(Serialize, Deserialize)]
struct Version {
    // The main version the workspace has taken in, or the previous main for a main step.
    base: Id,
    kind: Kind,
    contents: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
enum Kind {
    Draft {
        workspace: String,
        previous: Id,
    },
    Delivery {
        previous: Option<Id>,
        workspace: String,
    },
    Landing {
        draft: Id,
    },
    Revert {
        landing: Id,
    },
}

pub struct Center(Database);

fn content_key(bytes: &[u8]) -> String {
    let mut key = String::from("blob/");
    for byte in Sha256::digest(bytes) {
        write!(key, "{byte:02x}").unwrap();
    }
    key
}

impl Center {
    pub fn open(root: &Path) -> Result<Self> {
        std::fs::create_dir_all(root)?;
        Ok(Self(Database::open(&root.join("native-model.db"), true)?))
    }

    fn pointer(&self, key: &str) -> Result<Option<Id>> {
        self.0
            .get(key.as_bytes())?
            .map(|value| {
                let bytes = value.try_into().map_err(|_| Error::Corrupt(key.into()))?;
                Ok(Id::from_be_bytes(bytes))
            })
            .transpose()
    }

    fn point(&self, key: &str, id: Id) {
        self.0
            .put(key.as_bytes().to_vec(), id.to_be_bytes().to_vec());
    }

    fn record(&self, key: String) -> Result<Vec<u8>> {
        self.0.get(key.as_bytes())?.ok_or(Error::Corrupt(key))
    }

    fn version(&self, id: Id) -> Result<Version> {
        Ok(serde_json::from_slice(
            &self.record(format!("version/{id}"))?,
        )?)
    }

    fn append(&self, base: Id, kind: Kind, files: &Files) -> Result<Id> {
        let mut contents = BTreeMap::new();
        for (name, bytes) in files {
            let key = content_key(bytes);
            if self.0.get(key.as_bytes())?.is_none() {
                self.0.put(key.as_bytes().to_vec(), bytes.clone());
            }
            contents.insert(name.clone(), key);
        }
        let id = self.0.next_event();
        let version = Version {
            base,
            kind,
            contents,
        };
        self.0.put(
            format!("version/{id}").into_bytes(),
            serde_json::to_vec(&version)?,
        );
        Ok(id)
    }

    pub fn files(&self, id: Id) -> Result<Files> {
        if id == EMPTY {
            return Ok(Files::new());
        }
        self.0.read(|_| {
            let mut result = Files::new();
            for (name, key) in self.version(id)?.contents {
                let bytes = self.record(key.clone())?;
                if key != content_key(&bytes) {
                    return Err(Error::Corrupt(key));
                }
                result.insert(name, bytes);
            }
            Ok(result)
        })
    }

    pub fn main(&self) -> Result<Id> {
        Ok(self.pointer("main")?.unwrap_or(EMPTY))
    }

    pub fn current(&self, name: &str) -> Result<Option<Id>> {
        self.pointer(&format!("current/{name}"))
    }

    // Until confirmed, a proposal has its own identity, separate from the editable workspace.
    pub fn prepare(&self, name: &str) -> Result<Id> {
        self.0.write(Durability::Sync, |_| {
            let pending = format!("pending/{name}");
            if let Some(id) = self.pointer(&pending)? {
                return Ok(id);
            }
            let previous = self.current(name)?;
            let main = self.main()?;
            let files = match previous {
                Some(local) => self.follow(local, main)?,
                None => self.files(main)?,
            };
            let kind = Kind::Delivery {
                previous,
                workspace: name.into(),
            };
            let id = self.append(main, kind, &files)?;
            self.point(&pending, id);
            Ok(id)
        })
    }

    pub fn confirm(&self, name: &str, plan: Id, observed: &Files) -> Result<()> {
        self.0.write(Durability::Sync, |db| {
            let current = self.current(name)?;
            if current == Some(plan) {
                return Ok(());
            }
            let pending = format!("pending/{name}");
            if self.pointer(&pending)? != Some(plan) {
                return Err(Error::Changed);
            }
            let Kind::Delivery {
                previous,
                workspace,
            } = self.version(plan)?.kind
            else {
                return Err(Error::WrongKind(plan));
            };
            if previous != current || name != workspace {
                return Err(Error::Changed);
            }
            if self.files(plan)? != *observed {
                return Err(Error::Incomplete);
            }
            self.point(&format!("current/{name}"), plan);
            db.delete(pending.into_bytes());
            Ok(())
        })
    }

    // A save comes from the original editable directory, never the partial output of prepare.
    pub fn save(&self, name: &str, previous: Id, files: &Files) -> Result<Id> {
        self.0.write(Durability::Sync, |db| {
            if self.current(name)? != Some(previous) {
                return Err(Error::Changed);
            }
            let base = self.version(previous)?.base;
            let kind = Kind::Draft {
                workspace: name.into(),
                previous,
            };
            let id = self.append(base, kind, files)?;
            self.point(&format!("current/{name}"), id);
            db.delete(format!("pending/{name}").into_bytes());
            Ok(id)
        })
    }

    // An author's landed draft can have been reverted before their next delivery.
    // Changes made since that draft are theirs. Reapplying the entire draft would resurrect it.
    fn follow(&self, local: Id, main: Id) -> Result<Files> {
        let mut cursor = local;
        let base = loop {
            let version = self.version(cursor)?;
            let Kind::Draft { previous, .. } = version.kind else {
                break version.base;
            };
            if self.pointer(&format!("landed/{cursor}"))?.is_some() {
                break cursor;
            }
            cursor = previous;
        };
        merge(self.files(base)?, self.files(local)?, self.files(main)?)
    }

    pub fn land(&self, draft: Id) -> Result<Id> {
        self.advance(format!("landed/{draft}"), Kind::Landing { draft })
    }

    pub fn revert(&self, landing: Id) -> Result<Id> {
        self.advance(format!("reverted/{landing}"), Kind::Revert { landing })
    }

    fn advance(&self, receipt: String, step: Kind) -> Result<Id> {
        self.0.write(Durability::Sync, |_| {
            if let Some(id) = self.pointer(&receipt)? {
                return Ok(id);
            }
            let main = self.main()?;
            let files = match step {
                Kind::Landing { draft } => {
                    let Kind::Draft { workspace, .. } = self.version(draft)?.kind else {
                        return Err(Error::WrongKind(draft));
                    };
                    if self.current(&workspace)? != Some(draft) {
                        return Err(Error::Changed);
                    }
                    self.follow(draft, main)?
                }
                Kind::Revert { landing } => {
                    let target = self.version(landing)?;
                    if !matches!(target.kind, Kind::Landing { .. }) {
                        return Err(Error::WrongKind(landing));
                    }
                    merge(
                        self.files(landing)?,
                        self.files(target.base)?,
                        self.files(main)?,
                    )?
                }
                _ => unreachable!("only main steps are passed to advance"),
            };
            let id = self.append(main, step, &files)?;
            self.point("main", id);
            self.point(&receipt, id);
            Ok(id)
        })
    }
}

fn text(data: Option<&Vec<u8>>) -> Option<&str> {
    data.filter(|bytes| !bytes.contains(&0))
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
}

fn merge(base: Files, local: Files, main: Files) -> Result<Files> {
    let mut result = Files::new();
    let paths: BTreeSet<_> = base.keys().chain(local.keys()).chain(main.keys()).collect();
    for name in paths {
        let (old, left, right) = (base.get(name), local.get(name), main.get(name));
        if left == old || left == right {
            if let Some(bytes) = right {
                result.insert(name.clone(), bytes.clone());
            }
        } else if right == old {
            if let Some(bytes) = left {
                result.insert(name.clone(), bytes.clone());
            }
        } else {
            let conflict = || Error::Conflict(name.clone());
            let joined = diffy::merge(
                text(old).ok_or_else(conflict)?,
                text(left).ok_or_else(conflict)?,
                text(right).ok_or_else(conflict)?,
            )
            .map_err(|_| conflict())?;
            result.insert(name.clone(), joined.into_bytes());
        }
    }
    Ok(result)
}
