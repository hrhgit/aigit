//! Append-only JSON lines shared by file and request history.

use serde::de::DeserializeOwned;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// Append complete rows together, separating any interrupted prior row.
pub(super) fn append(path: &Path, batch: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    let needs_separator = match file.metadata()?.len() {
        0 => false,
        _ => {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0u8; 1];
            file.read_exact(&mut last)?;
            last[0] != b'\n'
        }
    };
    if needs_separator {
        let mut separated = Vec::with_capacity(batch.len() + 1);
        separated.push(b'\n');
        separated.extend_from_slice(batch);
        return file.write_all(&separated);
    }
    file.write_all(batch)
}

pub(super) fn read<T: DeserializeOwned>(path: &Path, mut accept: impl FnMut(T)) -> io::Result<()> {
    let mut reader = match File::open(path) {
        Ok(file) => BufReader::new(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut line = Vec::new();
    loop {
        line.clear();
        reader.read_until(b'\n', &mut line)?;
        // A concurrent append may have exposed only part of its last row.
        if line.last() != Some(&b'\n') {
            return Ok(());
        }
        if let Ok(row) = serde_json::from_slice(&line) {
            accept(row);
        }
    }
}

/// Read backwards in blocks, ignoring an incomplete or invalid final row.
pub(super) fn last<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let mut last = None;
    backwards(path, |row| {
        last = Some(row);
        false
    })?;
    Ok(last)
}

/// Visit complete rows from newest to oldest until the caller has enough.
pub(super) fn backwards<T: DeserializeOwned>(
    path: &Path,
    mut keep_reading: impl FnMut(T) -> bool,
) -> io::Result<()> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut offset = file.metadata()?.len();
    let mut block = [0; 4096];
    let mut line = Vec::new();
    let mut terminated = false;
    while offset != 0 {
        let size = offset.min(block.len() as u64) as usize;
        offset -= size as u64;
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut block[..size])?;
        for &byte in block[..size].iter().rev() {
            if byte == b'\n' {
                line.reverse();
                if let Ok(row) = serde_json::from_slice(&line)
                    && !keep_reading(row)
                {
                    return Ok(());
                }
                line.clear();
                terminated = true;
            } else if terminated {
                line.push(byte);
            }
        }
    }
    line.reverse();
    if let Ok(row) = serde_json::from_slice(&line) {
        keep_reading(row);
    }
    Ok(())
}
