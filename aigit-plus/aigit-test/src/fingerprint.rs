//! What a file contains, without reading it again while it has not changed.
//!
//! A content hash is remembered under the file's identity, length, modification
//! and status-change times, as git does for its index. Any write, replacement or
//! restored modification time changes one of them. A file changed so recently
//! that another write could still get the same times is hashed but not
//! remembered. Losing the store only costs hashing again.

use crate::platform::{self, Look, Stamp};
use crate::{Result, schedule};
use aigit_plugin_kit::{fsutil, git};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) type Digest = [u8; 32];

const STORE: &str = "fingerprints-v1";
const RECORD: usize = 80;
const DAY: u64 = 86_400;
/// Entries nobody asked for in this many days are dropped on the next write.
const KEEP_DAYS: u64 = 14;
/// Below this many files a second thread costs more than it saves.
const FILES_PER_THREAD: usize = 256;
/// Reading this much is worth a thread of its own.
const BYTES_PER_THREAD: u64 = 4 << 20;

pub(crate) struct Store {
    file: Option<PathBuf>,
    known: HashMap<Stamp, (Digest, u64)>,
    changed: bool,
}

/// A path as it is now: `digest` is absent for anything but a file.
pub(crate) struct Seen {
    pub look: Look,
    pub digest: Option<Digest>,
}

struct Found {
    look: Look,
    digest: Digest,
    /// Whether the times can be trusted to change with the next write.
    settled: bool,
}

impl Store {
    pub(crate) fn open() -> Self {
        Self::at(schedule::home().map(|home| home.join(STORE)))
    }

    fn at(file: Option<PathBuf>) -> Self {
        let bytes = file.as_deref().and_then(|f| std::fs::read(f).ok());
        let bytes = bytes.unwrap_or_default();
        let known = bytes.as_chunks().0.iter().map(decode).collect();
        Self {
            file,
            known,
            changed: false,
        }
    }

    /// Every path, in order; `None` for one that is not there.
    pub(crate) fn look(&mut self, paths: &[PathBuf]) -> io::Result<Vec<Option<Seen>>> {
        let looks = looks(paths)?;
        let today = seconds() / DAY;
        let mut missing = Vec::new();
        let mut bytes = 0;
        let mut seen = Vec::with_capacity(paths.len());
        for (i, look) in looks.into_iter().enumerate() {
            seen.push(look.map(|look| {
                let known = self.known.get_mut(&look.stamp).filter(|_| look.is_file);
                let digest = known.map(|(digest, day)| {
                    self.changed |= *day != today;
                    *day = today;
                    *digest
                });
                if digest.is_none() && look.is_file {
                    missing.push(i);
                    bytes += look.stamp.len;
                }
                Seen { look, digest }
            }));
        }
        let threads = (bytes / BYTES_PER_THREAD) as usize + missing.len() / FILES_PER_THREAD;
        let fresh = parallel(&missing, threads, |&i| read(&paths[i]))?;
        for (i, found) in missing.into_iter().zip(fresh) {
            seen[i] = found.map(
                |Found {
                     look,
                     digest,
                     settled,
                 }| {
                    if settled {
                        self.known.insert(look.stamp, (digest, today));
                        self.changed = true;
                    }
                    Seen {
                        look,
                        digest: Some(digest),
                    }
                },
            );
        }
        Ok(seen)
    }

    /// Two processes may save at once. The later one wins, the other's new
    /// entries are hashed again some day.
    pub(crate) fn save(&mut self) {
        let Some(file) = self.file.as_deref().filter(|_| self.changed) else {
            return;
        };
        let oldest = (seconds() / DAY).saturating_sub(KEEP_DAYS);
        self.known.retain(|_, (_, day)| *day >= oldest);
        let mut bytes = Vec::with_capacity(self.known.len() * RECORD);
        for (stamp, (digest, day)) in &self.known {
            encode(&mut bytes, stamp, digest, *day);
        }
        self.changed = fsutil::write_private_atomic(file, &bytes, false, false).is_err();
    }
}

/// Every path, in order, without its content.
pub(crate) fn looks(paths: &[PathBuf]) -> io::Result<Vec<Option<Look>>> {
    parallel(paths, paths.len() / FILES_PER_THREAD, |path| {
        platform::look(path)
    })
}

/// Tracked and new files of a worktree, without the ignored ones, each name
/// ending in a zero byte.
pub(crate) fn list(dirs: &git::RepoDirs) -> Result<Vec<u8>> {
    let args = [
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ];
    let output = git::output(git::command_for(dirs).args(args), None)?;
    Ok(output.checked(|| "列出工作目录的文件".into())?.stdout)
}

/// Hash with a small buffer rather than a memory map: a program may be linked
/// again meanwhile, and a mapped file that shrinks kills the reader.
fn read(path: &Path) -> io::Result<Option<Found>> {
    let mut buffer = vec![0; 1 << 18];
    for _ in 0..3 {
        let started = now();
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let Some(before) = platform::look(path)? else {
            continue;
        };
        let mut hash = blake3::Hasher::new();
        loop {
            match file.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => hash.update(&buffer[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
        }
        if platform::look(path)? == Some(before) {
            return Ok(Some(Found {
                look: before,
                digest: *hash.finalize().as_bytes(),
                settled: settled(before.stamp.changed.max(before.stamp.modified), started),
            }));
        }
    }
    Err(io::Error::other(format!("{} 一直在变", path.display())))
}

/// File times advance in ticks of up to 10 ms, on some file systems of a second.
fn settled(changed: i128, started: i128) -> bool {
    const SECOND: i128 = 1_000_000_000;
    let tick = if changed % SECOND == 0 {
        2 * SECOND
    } else {
        SECOND / 20
    };
    changed + tick < started
}

fn now() -> i128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i128)
}

fn seconds() -> u64 {
    (now() / 1_000_000_000) as u64
}

/// Run `work` over `items` on up to `threads` threads, results in order.
fn parallel<I: Sync, O: Send>(
    items: &[I],
    threads: usize,
    work: impl Fn(&I) -> io::Result<O> + Sync,
) -> io::Result<Vec<O>> {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let threads = threads.min(cores).min(items.len());
    if threads < 2 {
        return items.iter().map(work).collect();
    }
    // Small steps, so one large file does not hold up its neighbours.
    let step = (items.len() / threads / 8).max(1);
    let next = AtomicUsize::new(0);
    let run = || {
        let mut done = Vec::new();
        loop {
            let start = next.fetch_add(step, Ordering::Relaxed);
            if start >= items.len() {
                return done;
            }
            let end = (start + step).min(items.len());
            done.extend((start..end).map(|i| (i, work(&items[i]))));
        }
    };
    let mut all = std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads).map(|_| scope.spawn(run)).collect();
        let mut all = run();
        for other in others {
            all.extend(other.join().expect("hashing does not panic"));
        }
        all
    });
    all.sort_unstable_by_key(|(i, _)| *i);
    all.into_iter().map(|(_, result)| result).collect()
}

fn encode(out: &mut Vec<u8>, stamp: &Stamp, digest: &Digest, day: u64) {
    // Nanoseconds since 1970 fit 64 bits until the year 2262.
    let times = [stamp.modified as u64, stamp.changed as u64];
    for part in [stamp.device, stamp.file, stamp.len] {
        out.extend_from_slice(&part.to_le_bytes());
    }
    for part in times {
        out.extend_from_slice(&part.to_le_bytes());
    }
    out.extend_from_slice(digest);
    out.extend_from_slice(&day.to_le_bytes());
}

fn decode(record: &[u8; RECORD]) -> (Stamp, (Digest, u64)) {
    let part = |i: usize| u64::from_le_bytes(record[i * 8..][..8].try_into().unwrap());
    let stamp = Stamp {
        device: part(0),
        file: part(1),
        len: part(2),
        modified: i128::from(part(3) as i64),
        changed: i128::from(part(4) as i64),
    };
    let digest = record[40..72].try_into().unwrap();
    (stamp, (digest, part(9)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn digests(store: &mut Store, paths: &[PathBuf]) -> Vec<Option<Digest>> {
        let seen = store.look(paths).unwrap();
        seen.into_iter().map(|s| s?.digest).collect()
    }

    #[test]
    fn unchanged_files_are_not_read_again_and_every_change_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let paths: Vec<_> = (0..600).map(|i| dir.path().join(format!("f{i}"))).collect();
        for (i, path) in paths.iter().enumerate() {
            fs::write(path, format!("content {i}")).unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
        let mut first = Store::at(Some(store.clone()));
        let before = digests(&mut first, &paths);
        for (i, digest) in before.iter().enumerate() {
            let expected = blake3::hash(format!("content {i}").as_bytes());
            assert_eq!(digest.unwrap(), *expected.as_bytes());
        }
        first.save();

        let mut again = Store::at(Some(store.clone()));
        assert_eq!(again.known.len(), 600);
        // Prove that it is the remembered value that comes back.
        let stamp = platform::look(&paths[7]).unwrap().unwrap().stamp;
        again.known.get_mut(&stamp).unwrap().0 = [9; 32];
        assert_eq!(digests(&mut again, &paths)[7], Some([9; 32]));

        // Same length and the old modification time put back.
        let old = fs::metadata(&paths[3]).unwrap().modified().unwrap();
        fs::write(&paths[3], "CONTENT 3").unwrap();
        File::options()
            .write(true)
            .open(&paths[3])
            .unwrap()
            .set_modified(old)
            .unwrap();
        // Replaced by another file.
        fs::write(dir.path().join("new"), "content X").unwrap();
        fs::rename(dir.path().join("new"), &paths[4]).unwrap();
        fs::remove_file(&paths[5]).unwrap();
        let after = digests(&mut Store::at(Some(store)), &paths);
        let changed: Vec<_> = (0..600).filter(|&i| after[i] != before[i]).collect();
        assert_eq!(changed, [3, 4, 5]);
        assert_eq!(after[5], None);
    }

    #[test]
    fn a_file_written_just_now_is_not_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let mut store = Store::at(None);
        for i in 0..200 {
            fs::write(&path, format!("{i:03}")).unwrap();
            let expected = blake3::hash(format!("{i:03}").as_bytes());
            let got = digests(&mut store, std::slice::from_ref(&path));
            assert_eq!(got, [Some(*expected.as_bytes())]);
        }
        assert!(!settled(1_000_000_000_000, 1_001_000_000_000));
        assert!(settled(1_000_000_000_001, 1_000_100_000_000));
    }
}
