//! Bounded metadata reads and deterministic file ordering for host adapters.

use aigit_plugin_kit::platform;
use serde::de::DeserializeOwned;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const LIMIT: u64 = 64 * 1024;
const HEADER_LIMIT: u64 = 1024 * 1024;

/// Read a bounded metadata file or just the header of a JSONL transcript.
pub fn read_json<T: DeserializeOwned>(path: &Path, first_line: bool) -> Option<T> {
    let limit = if first_line { HEADER_LIMIT } else { LIMIT };
    // Reject links and special files before opening (opening a FIFO can block).
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() || !platform::same_inode(&file, path).ok()? {
        return None;
    }
    let mut reader = BufReader::new(file.take(limit + 1));
    let mut bytes = Vec::new();
    if first_line {
        reader.read_until(b'\n', &mut bytes).ok()?;
    } else {
        reader.read_to_end(&mut bytes).ok()?;
    }
    (bytes.len() <= limit as usize).then(|| serde_json::from_slice(&bytes).ok())?
}

/// Scan regular files in `dir` matching `accept(file_name, &metadata)`, sorted
/// by `(mtime, name)` newest-first (`newest_first = true`) or oldest-first,
/// optionally truncated to `limit`.
pub fn scan_dir_sorted(
    dir: &Path,
    newest_first: bool,
    limit: Option<usize>,
    mut accept: impl FnMut(&str, &fs::Metadata) -> bool,
) -> io::Result<Vec<PathBuf>> {
    let entries = fs::read_dir(dir)?;
    let mut files: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || !accept(&name, &meta) {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        files.push((modified, name, entry.path()));
    }
    if newest_first {
        files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    } else {
        files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    }
    if let Some(cap) = limit {
        files.truncate(cap);
    }
    Ok(files.into_iter().map(|(_, _, p)| p).collect())
}
