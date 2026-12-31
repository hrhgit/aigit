//! A process-local handle to a shared ordered store.
//! The event sequence, records and all secondary indexes advance together.
//! A reader pins the root, not the writer. Nested writes are savepoints.
#[cfg(test)]
mod crash;
mod frame;
mod index;
mod journal;

use index::{Changes, Tree};
pub use journal::UnsupportedFormat;
use journal::{Journal, Location, Snapshot};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;
use std::ops::Range;
use std::path::Path;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Durability {
    Buffered,
    Sync,
}

pub type Record = (Vec<u8>, Vec<u8>);

#[derive(Default)]
struct View {
    snapshot: Snapshot,
    durable: u64,
    sequence: u64,
    layers: Vec<Changes>,
}

impl View {
    fn tree(&self) -> Tree<'_> {
        Tree::open(self.snapshot.bytes())
    }

    fn get(&self, key: &[u8]) -> io::Result<Option<&[u8]>> {
        for layer in self.layers.iter().rev() {
            if let Some(value) = layer.get(key) {
                return Ok(value.as_deref());
            }
        }
        self.tree().get_checked(key)
    }

    fn scan(&self, range: Range<&[u8]>, reverse: bool, limit: usize) -> io::Result<Vec<Record>> {
        if limit == 0 || range.start >= range.end {
            return Ok(Vec::new());
        }
        let mut pending = BTreeMap::new();
        for layer in &self.layers {
            for (key, value) in layer.range::<[u8], _>((
                std::ops::Bound::Included(range.start),
                std::ops::Bound::Excluded(range.end),
            )) {
                pending.insert(key.as_slice(), value.as_deref());
            }
        }
        let mut rows = Vec::new();
        let mut drain_until = |until: Option<&[u8]>, rows: &mut Vec<Record>| {
            while rows.len() < limit {
                let next = if reverse {
                    pending.last_entry()
                } else {
                    pending.first_entry()
                };
                let Some(entry) = next else { break };
                if until.is_some_and(|key| {
                    if reverse {
                        *entry.key() < key
                    } else {
                        *entry.key() > key
                    }
                }) {
                    break;
                }
                let (key, value) = entry.remove_entry();
                if let Some(value) = value {
                    rows.push((key.to_vec(), value.to_vec()));
                }
                if Some(key) == until {
                    return true;
                }
            }
            false
        };
        self.tree().visit(range, reverse, |key, value| {
            let replaced = drain_until(Some(key), &mut rows);
            if !replaced && rows.len() < limit {
                rows.push((key.to_vec(), value.to_vec()));
            }
            rows.len() < limit
        })?;
        drain_until(None, &mut rows);
        Ok(rows)
    }
}

pub struct Database {
    location: Location,
    view: RefCell<View>,
    pinned: Cell<bool>,
}

impl Database {
    pub fn open(path: &Path, create: bool) -> io::Result<Self> {
        Self::open_in_session(path, create, None)
    }

    /// A caller with an OS boot identifier and file identity may cache a
    /// successful verification for this file on this boot. Pass None when
    /// either is unknown, including when opening offline disk images.
    pub fn open_in_session(path: &Path, create: bool, session: Option<u64>) -> io::Result<Self> {
        Ok(Self {
            location: Location::open(path, create, session)?,
            view: RefCell::default(),
            pinned: Cell::new(false),
        })
    }

    /// Published and retained lengths when recovery discarded bytes. Equal
    /// lengths indicate an unpublished suffix beyond the last live frame.
    pub fn recovered_tail(&self) -> Option<(u64, u64)> {
        self.location.rewind
    }

    fn pin(&self, journal: &Journal) -> io::Result<Pin<'_>> {
        let durable = journal.durable();
        let mut view = self.view.borrow_mut();
        let snapshot = journal.snapshot(std::mem::take(&mut view.snapshot))?;
        let tree = Tree::open(snapshot.bytes());
        tree.validate(durable)?;
        view.sequence = tree.sequence;
        view.durable = durable;
        view.snapshot = snapshot;
        self.pinned.set(true);
        Ok(Pin(self))
    }

    /// Pin both the record index and event watermarks for the closure.
    pub fn read<T, E: From<io::Error>>(
        &self,
        f: impl FnOnce(&Self) -> Result<T, E>,
    ) -> Result<T, E> {
        if self.pinned.get() {
            return f(self);
        }
        let _lease = self.location.read_lease()?;
        let _pin = self.pin(self.location.current()?.as_ref())?;
        f(self)
    }

    /// Conditions are evaluated against the latest committed root under
    /// the writer lock. A failed sub-request discards only its own edits.
    pub fn write<T, E: From<io::Error>>(
        &self,
        durability: Durability,
        f: impl FnOnce(&Self) -> Result<T, E>,
    ) -> Result<T, E> {
        if self.pinned.get() {
            assert_eq!(durability, Durability::Buffered);
            return self.savepoint(f);
        }
        let (_lease, journal) = self.location.for_write()?;
        let writer = journal.writer()?;
        let _pin = self.pin(&journal)?;
        self.view.borrow_mut().layers.push(Changes::new());
        let result = f(self)?;
        let mut view = self.view.borrow_mut();
        let edits = view.layers.pop().unwrap();
        let sequence = view.sequence;
        let changed = !edits.is_empty() || sequence != view.tree().sequence;
        let end = if changed {
            let frame = view.tree().frame(edits, sequence)?;
            journal.append(&writer, &view.snapshot, &frame)?
        } else {
            view.snapshot.bytes().len()
        };
        drop(writer);
        if durability == Durability::Sync && (changed || sequence > view.durable) {
            journal.sync(end, sequence)?;
        }
        Ok(result)
    }

    fn savepoint<T, E>(&self, f: impl FnOnce(&Self) -> Result<T, E>) -> Result<T, E> {
        let sequence = {
            let mut view = self.view.borrow_mut();
            assert!(!view.layers.is_empty(), "write inside a read snapshot");
            view.layers.push(Changes::new());
            view.sequence
        };
        let result = f(self);
        let mut view = self.view.borrow_mut();
        let edits = view.layers.pop().unwrap();
        if result.is_ok() {
            view.layers.last_mut().unwrap().extend(edits);
        } else {
            view.sequence = sequence;
        }
        result
    }

    pub fn get(&self, key: &[u8]) -> io::Result<Option<Vec<u8>>> {
        self.read(|db| Ok(db.view.borrow().get(key)?.map(<[u8]>::to_vec)))
    }

    /// Half-open interval in byte order. Limits apply after overlaying
    /// uncommitted replacements and deletions, in either direction.
    pub fn scan(
        &self,
        range: Range<&[u8]>,
        reverse: bool,
        limit: usize,
    ) -> io::Result<Vec<Record>> {
        self.read(|db| db.view.borrow().scan(range, reverse, limit))
    }

    pub fn put(&self, key: Vec<u8>, value: Vec<u8>) {
        self.stage(key, Some(value));
    }

    pub fn delete(&self, key: Vec<u8>) {
        self.stage(key, None);
    }

    fn stage(&self, key: Vec<u8>, value: Option<Vec<u8>>) {
        let mut view = self.view.borrow_mut();
        view.layers
            .last_mut()
            .expect("write transaction")
            .insert(key, value);
    }

    pub fn next_event(&self) -> u64 {
        let mut view = self.view.borrow_mut();
        assert!(!view.layers.is_empty(), "event outside a write transaction");
        view.sequence += 1;
        view.sequence
    }

    /// (last event visible in this snapshot, last event confirmed on disk).
    pub fn watermarks(&self) -> io::Result<(u64, u64)> {
        self.read(|db| {
            let view = db.view.borrow();
            Ok((view.sequence, view.durable))
        })
    }

    pub fn sync_events(&self) -> io::Result<()> {
        self.read(|db| {
            let view = db.view.borrow();
            // A savepoint can still roll back numbers allocated in this transaction.
            let committed = view.tree().sequence;
            if committed > view.durable {
                db.location
                    .sync(&view.snapshot, committed, !view.layers.is_empty())?;
            }
            Ok(())
        })
    }
}

struct Pin<'a>(&'a Database);

impl Drop for Pin<'_> {
    fn drop(&mut self) {
        let mut view = self.0.view.borrow_mut();
        view.layers.clear();
        if journal::PIN_FILE {
            view.snapshot = Snapshot::default();
        }
        self.0.pinned.set(false);
    }
}
