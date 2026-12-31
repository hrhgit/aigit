//! Only the first page is mutable. END publishes the live prefix; SYNCED
//! protects the prefix that has crossed both persistence barriers. DURABLE
//! is the (possibly older) event number visible to on-disk readers.
use crate::{frame, invalid};
use memmap2::{MmapOptions, MmapRaw};
use std::fs::{File, Metadata};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

mod compact;
mod platform;
pub(crate) use compact::Location;
pub(crate) use platform::PIN_FILE;

const MAGIC: &[u8; 8] = b"AIGITDB2";
const HEADER: usize = 4096;
const WINDOW: usize = 256 * 1024;
const END: usize = 8;
const DURABLE: usize = 16;
const SYNCED: usize = 24;
const CHECKED: usize = 32;
const WRITING: usize = 40;
const GENERATION: usize = 64;
const NEXT_CHECK: usize = 72;
const INSTALLING: usize = 80;

/// Opening a different file format is distinct from damage to a known journal.
#[derive(Debug)]
pub struct UnsupportedFormat;

impl std::fmt::Display for UnsupportedFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("expected an AIGITDB2 header")
    }
}

impl std::error::Error for UnsupportedFormat {}

/// Only the pinned prefix of a raw mapping is ever borrowed as a slice.
#[derive(Default)]
pub(crate) struct Snapshot {
    data: Option<MmapRaw>,
    end: usize,
    generation: u64,
}

impl Snapshot {
    fn capacity(&self) -> usize {
        self.data.as_ref().map_or(0, MmapRaw::len)
    }

    pub fn bytes(&self) -> &[u8] {
        let Some(data) = &self.data else { return &[] };
        // SAFETY: refresh bounds end by this mapping's length. Writers never
        // modify a published prefix during the lifetime of a reader.
        unsafe { std::slice::from_raw_parts(data.as_ptr(), self.end) }
    }
}

pub(crate) struct Journal {
    file: File,
    header: MmapRaw,
    session: Option<u64>,
}

pub(crate) struct Writer<'a>(&'a File);

impl Drop for Writer<'_> {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl Journal {
    fn open(path: &Path, create: bool, session: Option<u64>) -> io::Result<Self> {
        let mut file = File::options()
            .read(true)
            .write(true)
            .create(create)
            .open(path)?;
        let mut meta = file.metadata()?;
        if create && meta.len() == 0 {
            file.lock()?;
            if file.metadata()?.len() == 0 {
                let mut page = [0; HEADER];
                page[..MAGIC.len()].copy_from_slice(MAGIC);
                file.write_all(&page)?;
                file.sync_all()?;
            }
            file.unlock()?;
            meta = file.metadata()?;
        }
        if meta.len() < HEADER as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                UnsupportedFormat,
            ));
        }
        let header = MmapOptions::new().len(HEADER).map_raw(&file)?;
        // SAFETY: these first eight bytes are immutable after initialization.
        // The atomic words beyond them never become part of a byte slice.
        let magic = unsafe { std::slice::from_raw_parts(header.as_ptr(), MAGIC.len()) };
        if magic != MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                UnsupportedFormat,
            ));
        }
        Ok(Self {
            file,
            header,
            session,
        })
    }

    fn word(&self, offset: usize) -> &AtomicU64 {
        // SAFETY: page-aligned writable mapping, offsets are multiples of eight.
        // No non-atomic access to these words after initialization.
        unsafe { AtomicU64::from_ptr(self.header.as_mut_ptr().add(offset).cast()) }
    }

    fn load(&self, offset: usize) -> u64 {
        self.word(offset).load(Ordering::Acquire)
    }

    fn store(&self, offset: usize, value: u64) {
        self.word(offset).store(value, Ordering::Release);
    }

    pub fn writer(&self) -> io::Result<Writer<'_>> {
        self.file.lock()?;
        Ok(Writer(&self.file))
    }

    pub fn durable(&self) -> u64 {
        self.load(DURABLE)
    }

    // A cache hint, never a checkpoint. The OS boot and file identity must
    // match. A restored copy or an out-of-band edit also forces a new check.
    fn stamp(&self, meta: &Metadata) -> Option<u64> {
        let mut tag = DefaultHasher::new();
        self.session?.hash(&mut tag);
        meta.len().hash(&mut tag);
        meta.modified().ok()?.hash(&mut tag);
        self.load(END).hash(&mut tag);
        Some(tag.finish().max(1))
    }

    fn checked(&self, meta: &Metadata) -> bool {
        let checked = self.load(CHECKED);
        checked != 0 && self.stamp(meta) == Some(checked) && self.load(SYNCED) <= self.load(END)
    }

    fn remember(&self) {
        let stamp = self
            .session
            .and_then(|_| self.file.metadata().ok())
            .and_then(|meta| self.stamp(&meta));
        self.store(CHECKED, stamp.unwrap_or(0));
    }

    fn checkpoint(bytes: &[u8], synced: u64, durable: u64) -> io::Result<frame::Cursor> {
        if synced > bytes.len() as u64 {
            return Err(damaged((HEADER + bytes.len()) as u64, "文件短于已同步的帧"));
        }
        let mut cursor = frame::Cursor::default();
        let confirmed = &bytes[..synced as usize];
        while cursor.end < confirmed.len() {
            cursor
                .advance(confirmed)
                .map_err(|e| damaged((HEADER + cursor.end) as u64, e))?;
        }
        if durable > cursor.sequence {
            return Err(damaged(DURABLE as u64, "事件落盘水位超过已同步帧的事件号"));
        }
        Ok(cursor)
    }

    /// Only a cold opener takes the writer lock. A concurrent opener might
    /// already have repaired the journal while we waited for it.
    fn recover(&self) -> io::Result<Option<(u64, u64)>> {
        let writer = self.writer()?;
        let meta = self.file.metadata()?;
        if self.checked(&meta) {
            return Ok(None);
        }
        let durable = self.durable();
        let synced = self.load(SYNCED);
        let published = self.load(END);
        let available = meta.len() - HEADER as u64;
        let limit = usize::try_from(published.max(synced).min(available))
            .map_err(|_| invalid("journal length is not representable"))?;
        // SAFETY: the writer lock excludes appends and repairs. Drop the
        // mapping before modifying any discarded bytes. Skip the mutable header.
        let mapping = if available == 0 {
            None
        } else {
            Some(unsafe { MmapOptions::new().offset(HEADER as u64).map(&self.file)? })
        };
        let bytes = mapping.as_deref().unwrap_or_default();
        let mut cursor = Self::checkpoint(bytes, synced, durable)?;
        while cursor.end < limit && cursor.advance(&bytes[..limit]).is_ok() {}
        let residue = bytes[cursor.end..].iter().any(|&byte| byte != 0);
        drop(mapping);
        let end = cursor.end as u64;
        if residue || published != end || self.load(WRITING) != 0 {
            self.discard_suffix(&writer, end, available)?;
        }
        if self.session.is_some() {
            // On systems that update mtime on the first mapped write, dirty
            // the header before sampling it. This must follow validation.
            self.store(CHECKED, 0);
            self.remember();
        }
        let expected = published.max(synced);
        Ok((residue || end < expected).then_some((expected, end)))
    }

    /// An unpublished frame can be intact. If a later append reuses its
    /// offset and loses *all* data pages but saves END, the old checksum
    /// would still match. Clear stale bytes durably before permitting reuse.
    fn discard_suffix(&self, writer: &Writer<'_>, end: u64, available: u64) -> io::Result<()> {
        self.store(WRITING, 1);
        self.store(END, end);
        #[cfg(test)]
        crate::crash::point("rewound");
        let mut file = writer.0;
        file.seek(SeekFrom::Start(HEADER as u64 + end))?;
        io::copy(&mut io::repeat(0).take(available - end), &mut file)?;
        #[cfg(test)]
        crate::crash::point("cleared");
        self.header.flush()?;
        file.sync_data()?;
        #[cfg(test)]
        crate::crash::point("cleanup_synced");
        self.store(WRITING, 0);
        Ok(())
    }

    pub fn snapshot(&self, previous: Snapshot) -> io::Result<Snapshot> {
        let end = usize::try_from(self.load(END))
            .map_err(|_| invalid("published journal length is not representable"))?;
        let file_len = self.file.metadata()?.len();
        if file_len < HEADER as u64 || end as u64 > file_len - HEADER as u64 {
            return Err(invalid("published journal length exceeds file length"));
        }
        if end != 0 && end < frame::MIN_LEN {
            return Err(invalid("published journal is shorter than a frame"));
        }
        let generation = self.load(GENERATION);
        let data = if previous.generation == generation && end <= previous.capacity() {
            previous.data
        } else if end != 0 {
            let mapping = MmapOptions::new()
                .offset(HEADER as u64)
                .map_raw_read_only(&self.file)?;
            if end > mapping.len() {
                return Err(invalid(
                    "published journal length exceeds mapped file length",
                ));
            }
            Some(mapping)
        } else {
            None
        };
        Ok(Snapshot {
            data,
            end,
            generation,
        })
    }

    pub fn append(
        &self,
        writer: &Writer<'_>,
        snapshot: &Snapshot,
        frame: &[u8],
    ) -> io::Result<usize> {
        let mut file = writer.0;
        if self.load(WRITING) != 0 {
            // Another writer died while this handle was already open.
            self.discard_suffix(
                writer,
                snapshot.end as u64,
                file.metadata()?.len() - HEADER as u64,
            )?;
        }
        let new_end = snapshot.end + frame.len();
        self.store(WRITING, 1);
        if new_end > snapshot.capacity() {
            let reserved = (HEADER + new_end.next_multiple_of(WINDOW)) as u64;
            if file.metadata()?.len() < reserved {
                // SetEndOfFile cannot resize a mapped file on Windows. A write
                // past EOF extends it without unmapping other readers' views.
                file.seek(SeekFrom::Start(reserved - 1))?;
                file.write_all(&[0])?;
            }
        }
        file.seek(SeekFrom::Start((HEADER + snapshot.end) as u64))?;
        #[cfg(test)]
        let frame = {
            crate::crash::point("reserved");
            let (first, rest) = frame.split_at(frame.len() / 2);
            file.write_all(first)?;
            crate::crash::point("partial");
            rest
        };
        file.write_all(frame)?;
        #[cfg(test)]
        crate::crash::point("written");
        self.store(END, new_end as u64);
        #[cfg(test)]
        crate::crash::point("published");
        self.store(WRITING, 0);
        self.remember();
        Ok(new_end)
    }

    /// A sync may finish out of order or cover only a pinned old root. No
    /// writer lock is needed. Flush the mapped checkpoint before allowing
    /// even a concurrent on_disk reader to hand out the new sequence.
    pub fn sync(&self, end: usize, sequence: u64) -> io::Result<()> {
        self.file.sync_data()?;
        #[cfg(test)]
        crate::crash::point("data_synced");
        self.word(SYNCED).fetch_max(end as u64, Ordering::Release);
        #[cfg(test)]
        crate::crash::point("checkpoint");
        self.header.flush()?;
        self.file.sync_data()?;
        #[cfg(test)]
        crate::crash::point("checkpoint_synced");
        self.word(DURABLE).fetch_max(sequence, Ordering::Release);
        #[cfg(test)]
        crate::crash::point("durable");
        // The first mapped write after a flush may also advance mtime.
        if self.session.is_some() {
            self.remember();
        }
        Ok(())
    }
}

fn damaged(at: u64, reason: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("字节 {at} 处损坏：{reason}"),
    )
}

#[test]
fn unchanged_file_on_the_same_boot_can_skip_the_recovery_lock_and_scan() -> io::Result<()> {
    use crate::{Database, Durability};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.db");
    let db = Database::open_in_session(&path, true, Some(1))?;
    let hot = || -> io::Result<bool> { Ok(db.location.current()?.checked(&path.metadata()?)) };
    assert!(hot()?);
    db.write(Durability::Buffered, |tx| -> io::Result<()> {
        tx.next_event();
        tx.put(b"event".to_vec(), vec![42; 1024]);
        Ok(())
    })?;
    assert!(hot()?);
    db.sync_events()?;
    assert!(hot()?);
    let peer = Database::open_in_session(&path, false, Some(1))?;
    assert_eq!(peer.watermarks()?, (1, 1));
    drop(peer);
    let after_boot = Database::open_in_session(&path, false, Some(2))?;
    assert!(!hot()?);
    assert!(after_boot.location.current()?.checked(&path.metadata()?));
    Ok(())
}
