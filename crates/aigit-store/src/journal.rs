//! Only the first page is mutable. A release store publishes the length
//! of a complete frame. Readers borrow only that immutable prefix.
use memmap2::{MmapOptions, MmapRaw};
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const MAGIC: &[u8; 8] = b"AIGITDB1";
const HEADER: usize = 4096;
const WINDOW: usize = 256 * 1024;
const END: usize = 8;
const DURABLE: usize = 16;

/// File space is reserved in windows to amortize mapping and page faults.
/// The unused suffix is accessible only as a raw mapping. Each reader borrows
/// at most the committed length it observed when it pinned its snapshot.
#[derive(Default)]
pub(crate) struct Snapshot {
    data: Option<MmapRaw>,
    end: usize,
}

impl Snapshot {
    fn capacity(&self) -> usize {
        self.data.as_ref().map_or(0, MmapRaw::len)
    }

    pub fn bytes(&self) -> &[u8] {
        let Some(data) = &self.data else { return &[] };
        // SAFETY: refresh bounds end by this mapping's length. The writer
        // publishes a prefix only once and never rewrites or truncates it.
        unsafe { std::slice::from_raw_parts(data.as_ptr(), self.end) }
    }
}

pub(crate) struct Journal {
    file: File,
    header: MmapRaw,
}

pub(crate) struct Writer<'a>(&'a File);

impl Drop for Writer<'_> {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl Journal {
    pub fn open(path: &Path, create: bool) -> io::Result<Self> {
        let mut file = File::options()
            .read(true)
            .write(true)
            .create(create)
            .open(path)?;
        if create && file.metadata()?.len() == 0 {
            file.lock()?;
            if file.metadata()?.len() == 0 {
                let mut page = [0; HEADER];
                page[..MAGIC.len()].copy_from_slice(MAGIC);
                file.write_all(&page)?;
            }
            file.unlock()?;
        }
        if file.metadata()?.len() < HEADER as u64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let header = MmapOptions::new().len(HEADER).map_raw(&file)?;
        // SAFETY: these first eight bytes are immutable after initialization.
        // The atomic words beyond them never become part of a byte slice.
        let magic = unsafe { std::slice::from_raw_parts(header.as_ptr(), MAGIC.len()) };
        if magic != MAGIC {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self { file, header })
    }

    fn word(&self, offset: usize) -> &AtomicU64 {
        // SAFETY: page-aligned, writable mapping. Both offsets are multiples
        // of eight. No non-atomic access to these words after initialization.
        unsafe { AtomicU64::from_ptr(self.header.as_mut_ptr().add(offset).cast()) }
    }

    pub fn writer(&self) -> io::Result<Writer<'_>> {
        self.file.lock()?;
        Ok(Writer(&self.file))
    }

    pub fn durable(&self) -> u64 {
        self.word(DURABLE).load(Ordering::Acquire)
    }

    pub fn refresh(&self, snapshot: &mut Snapshot) -> io::Result<()> {
        let end = usize::try_from(self.word(END).load(Ordering::Acquire))
            .map_err(|_| invalid_data("published journal length is not representable"))?;
        let file_len = self.file.metadata()?.len();
        if file_len < HEADER as u64 {
            return Err(invalid_data("journal header is truncated"));
        }
        let available = file_len - HEADER as u64;
        if end as u64 > available {
            return Err(invalid_data("published journal length exceeds file length"));
        }
        if end != 0 && end < 16 {
            return Err(invalid_data("published journal is shorter than its footer"));
        }
        if end > snapshot.capacity() {
            let mapping = MmapOptions::new()
                .offset(HEADER as u64)
                .map_raw_read_only(&self.file)?;
            if end > mapping.len() {
                return Err(invalid_data(
                    "published journal length exceeds mapped file length",
                ));
            }
            snapshot.data = Some(mapping);
        }
        snapshot.end = end;
        Ok(())
    }

    pub fn append(&self, writer: &Writer<'_>, snapshot: &Snapshot, frame: &[u8]) -> io::Result<()> {
        let mut file = writer.0;
        let new_end = snapshot.end + frame.len();
        if new_end > snapshot.capacity() {
            let reserved = new_end.next_multiple_of(WINDOW);
            file.set_len((HEADER + reserved) as u64)?;
        }
        file.seek(SeekFrom::Start((HEADER + snapshot.end) as u64))?;
        file.write_all(frame)?;
        self.word(END).store(new_end as u64, Ordering::Release);
        Ok(())
    }

    /// The sequence is advertised as durable only after both the committed
    /// end and the log have been flushed. A later flush can cover many frames.
    pub fn sync(&self, sequence: u64) -> io::Result<()> {
        self.file.sync_data()?;
        self.word(DURABLE).fetch_max(sequence, Ordering::Release);
        Ok(())
    }
}

fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
