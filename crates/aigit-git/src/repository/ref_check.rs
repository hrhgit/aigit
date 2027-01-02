//! Recheck one known direct ref between reads, without retaining Git handles.
use super::Repository;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub struct RefCheck {
    loose: PathBuf,
    packed: PathBuf,
    expected: gix::ObjectId,
    record: Vec<u8>,
    offset: Option<u64>,
    buffer: Vec<u8>,
}

impl RefCheck {
    /// The caller must have established the files backend and resolved this
    /// name to the expected commit. A negative result needs normal resolution.
    pub fn new(common: &Path, name: &str, expected: &str) -> Option<Self> {
        Some(Self {
            loose: Repository::shared_ref_path(common, name)?,
            packed: common.join("packed-refs"),
            expected: gix::ObjectId::from_hex(expected.as_bytes()).ok()?,
            record: format!("\n{expected} {name}\n").into_bytes(),
            offset: None,
            buffer: Vec::new(),
        })
    }

    pub fn unchanged(&mut self) -> bool {
        match fs::symlink_metadata(&self.loose) {
            Ok(meta) if meta.is_file() => {
                Repository::read_loose(&self.loose) == Some(self.expected)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.check_packed().unwrap_or(false),
            _ => false,
        }
    }

    fn check_packed(&mut self) -> io::Result<bool> {
        let mut file = File::open(&self.packed)?;
        if let Some(offset) = self.offset {
            // Only the position is a hint. Re-read both line boundaries,
            // name and id, even on a same-size rewrite with the same mtime.
            let row = if offset == 0 {
                &self.record[1..]
            } else {
                &self.record[..]
            };
            file.seek(SeekFrom::Start(offset.saturating_sub(1)))?;
            self.buffer.resize(row.len(), 0);
            file.read_exact(&mut self.buffer)?;
            return Ok(self.buffer == row);
        }
        let mut reader = BufReader::new(file);
        let mut offset = 0;
        loop {
            self.buffer.clear();
            let bytes = reader.read_until(b'\n', &mut self.buffer)?;
            if bytes == 0 {
                return Ok(false);
            }
            if self.buffer == self.record[1..] {
                self.offset = Some(offset);
                return Ok(true);
            }
            offset += bytes as u64;
        }
    }
}
