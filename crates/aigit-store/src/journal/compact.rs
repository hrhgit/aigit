//! A shared lease binds each writer and sync to the current name. Only a
//! replacement needs the exclusive lease. Never wait for pinned readers:
//! on Windows a busy mapping leaves the work for the next writer.
use super::platform::{self, PIN_FILE};
use super::{
    DURABLE, END, GENERATION, HEADER, INSTALLING, Journal, MAGIC, NEXT_CHECK, SYNCED, Snapshot,
    WINDOW, Writer, damaged,
};
use crate::{frame, index::Tree, invalid};
use std::cell::RefCell;
use std::fs::{self, File};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const STAGE: usize = 88;

pub(crate) struct Location {
    path: PathBuf,
    gate: File,
    cache: RefCell<Option<Arc<Journal>>>,
    session: Option<u64>,
    pub rewind: Option<(u64, u64)>,
}

impl Location {
    pub fn open(path: &Path, create: bool, session: Option<u64>) -> io::Result<Self> {
        // A symbolic link and its target must share one lock and one rename.
        let path = match path.canonicalize() {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                drop(Journal::open(path, true, session)?);
                path.canonicalize()?
            }
            result => result?,
        };
        let mut name = path.as_os_str().to_owned();
        name.push(".lock");
        // An unsupported or missing database must not create ancillary files.
        if !Path::new(&name).try_exists()? {
            drop(Journal::open(&path, create, session)?);
        }
        let gate = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(name)?;
        let mut location = Self {
            path,
            gate,
            session,
            cache: RefCell::default(),
            rewind: None,
        };
        location.rewind = {
            let _lease = location.shared()?;
            let journal = Journal::open(&location.path, create, session)?;
            let rewind = if journal.checked(&journal.file.metadata()?) {
                None
            } else {
                journal.recover()?
            };
            journal.finish_install(&location.path)?;
            location.cache(journal);
            rewind
        };
        Ok(location)
    }

    fn shared(&self) -> io::Result<Writer<'_>> {
        self.gate.lock_shared()?;
        Ok(Writer(&self.gate))
    }

    pub fn read_lease(&self) -> io::Result<Option<Writer<'_>>> {
        PIN_FILE.then(|| self.shared()).transpose()
    }

    fn cache(&self, journal: Journal) -> Arc<Journal> {
        let journal = Arc::new(journal);
        if !PIN_FILE {
            self.cache.replace(Some(journal.clone()));
        }
        journal
    }

    pub fn current(&self) -> io::Result<Arc<Journal>> {
        // STAGE is set before replacement and never cleared in a retired file.
        // A reader racing the rename can still pin that immutable prefix.
        if let Some(journal) = &*self.cache.borrow()
            && journal.load(STAGE) == 0
        {
            return Ok(journal.clone());
        }
        let journal = Journal::open(&self.path, false, self.session)?;
        journal.finish_install(&self.path)?;
        Ok(self.cache(journal))
    }

    pub fn for_write(&self) -> io::Result<(Writer<'_>, Arc<Journal>)> {
        let lease = self.shared()?;
        let journal = self.current()?;
        if !journal.due() {
            return Ok((lease, journal));
        }
        drop(journal);
        drop(lease);
        // On Unix readers need no lease. Join the queue so a steady stream
        // of writers cannot keep the file growing indefinitely. Windows
        // snapshots can call another writer, so they must never be waited on.
        let exclusive = if PIN_FILE {
            self.gate.try_lock()
        } else {
            self.gate.lock().map_err(fs::TryLockError::Error)
        };
        match exclusive {
            Ok(()) => {
                let _exclusive = Writer(&self.gate);
                #[cfg(test)]
                let start = std::time::Instant::now();
                let current = Journal::open(&self.path, false, self.session)?;
                if current.due() {
                    current.compact(&self.path)?;
                    #[cfg(test)]
                    crate::crash::LOCK_TIME.set(start.elapsed());
                }
            }
            Err(fs::TryLockError::WouldBlock) => (),
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
        Ok((self.shared()?, self.current()?))
    }

    pub fn sync(&self, snapshot: &Snapshot, sequence: u64, writing: bool) -> io::Result<()> {
        // Writers and Windows readers already hold their lease.
        let _lease = (!writing && !PIN_FILE).then(|| self.shared()).transpose()?;
        let journal = self.current()?;
        if snapshot.generation == journal.load(GENERATION) {
            journal.sync(snapshot.end, sequence)
        } else {
            // The entire preceding generation was checkpointed by replacement.
            // Only the event number carries over, never its byte offset.
            journal
                .word(DURABLE)
                .fetch_max(sequence, std::sync::atomic::Ordering::Release);
            Ok(())
        }
    }
}

impl Journal {
    fn due(&self) -> bool {
        self.load(END) >= self.load(NEXT_CHECK).max(2 * WINDOW as u64)
    }

    fn compact(self, path: &Path) -> io::Result<()> {
        let snapshot = self.snapshot(Snapshot::default())?;
        let bytes = snapshot.bytes();
        let mut cursor = Self::checkpoint(bytes, self.load(SYNCED), self.durable())?;
        while cursor.end < bytes.len() {
            cursor
                .advance(bytes)
                .map_err(|e| damaged((HEADER + cursor.end) as u64, e))?;
        }
        let packed = Tree::open(bytes).compact()?;
        let len = packed.len() as u64;
        if len * 3 > bytes.len() as u64 * 2 {
            // Mostly new records. Amortize the next inspection over a doubling.
            self.store(NEXT_CHECK, bytes.len() as u64 * 2);
            return Ok(());
        }
        let mut page = [0; HEADER];
        page[..MAGIC.len()].copy_from_slice(MAGIC);
        for (at, value) in [
            (END, len),
            (SYNCED, len),
            (DURABLE, self.durable()),
            (GENERATION, snapshot.generation + 1),
            (NEXT_CHECK, 2 * len),
            (INSTALLING, 1),
        ] {
            page[at..at + 8].copy_from_slice(&value.to_ne_bytes());
        }
        let temp = self.stage(path)?;
        let mut file = File::create_new(&temp)?;
        #[cfg(test)]
        crate::crash::point("compact_created");
        file.set_permissions(self.file.metadata()?.permissions())?;
        file.write_all(&page)?;
        #[cfg(test)]
        crate::crash::point("compact_header");
        #[cfg(test)]
        {
            let (first, second) = packed.split_at(packed.len() / 2);
            file.write_all(first)?;
            crate::crash::point("compact_partial");
            file.write_all(second)?;
        }
        #[cfg(not(test))]
        file.write_all(&packed)?;
        #[cfg(test)]
        crate::crash::point("compact_written");
        file.sync_all()?;
        #[cfg(test)]
        crate::crash::point("compact_synced");
        // SAFETY: the private file is complete, not yet published, and
        // immutable until this read-only mapping is dropped.
        let saved = unsafe { memmap2::Mmap::map(&file)? };
        if saved.get(..HEADER) != Some(&page) || saved[HEADER..] != packed {
            return Err(invalid("整理后读回的数据与写入内容不符"));
        }
        frame::Cursor::default().advance(&saved[HEADER..])?;
        drop(saved);
        drop(file);
        drop(snapshot);
        drop(self);
        #[cfg(test)]
        crate::crash::point("compact_verified");
        platform::replace(&temp, path)?;
        #[cfg(test)]
        crate::crash::point("compact_replaced");
        Journal::open(path, false, None)?.finish_install(path)
    }

    // Record the private scratch name before creating it. Even a torn file
    // can then be removed after a kill without scanning or trusting its bytes.
    fn stage(&self, path: &Path) -> io::Result<PathBuf> {
        let name = |id: u64| {
            let mut name = path.as_os_str().to_owned();
            name.push(format!(".{id:016x}.compact"));
            PathBuf::from(name)
        };
        let old = self.load(STAGE);
        if old != 0 {
            match fs::remove_file(name(old)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => (),
            }
        }
        let id = RandomState::new().hash_one(path).max(1);
        self.store(STAGE, id);
        #[cfg(test)]
        crate::crash::point("compact_marked");
        self.header.flush()?;
        self.file.sync_all()?;
        #[cfg(test)]
        crate::crash::point("compact_staged");
        Ok(name(id))
    }

    fn finish_install(&self, path: &Path) -> io::Result<()> {
        if self.load(INSTALLING) != 0 {
            platform::sync_parent(path)?;
            #[cfg(test)]
            crate::crash::point("compact_directory");
            self.store(INSTALLING, 0);
            #[cfg(test)]
            crate::crash::point("compact_installed");
        }
        Ok(())
    }
}
