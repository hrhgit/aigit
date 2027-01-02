//! Darwin returns variable records with 4-byte field alignment. A directory
//! must be fully decoded before its entries can be counted by the caller.
use super::{DiskEntry, DiskMetadata, EntryType, FileDiskInfo, FileStat};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

// sys/attr.h. Request entry errors explicitly: without this bit inaccessible
// entries can be omitted from a successful bulk read.
const ATTR_CMN_ERROR: u32 = 0x2000_0000;
const COMMON: u32 = libc::ATTR_CMN_RETURNED_ATTRS
    | libc::ATTR_CMN_NAME
    | libc::ATTR_CMN_DEVID
    | libc::ATTR_CMN_OBJTYPE
    | libc::ATTR_CMN_MODTIME
    | libc::ATTR_CMN_FILEID;
const FILE: u32 =
    libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE | libc::ATTR_FILE_DATALENGTH;

pub(super) fn read(dir: &Path, buffer: &mut Vec<u8>) -> Option<Vec<DiskEntry>> {
    fold(dir, buffer, |entries: &mut Vec<_>, name, metadata| {
        entries.push(DiskEntry {
            name: name.to_owned(),
            metadata,
        });
        Some(())
    })
}

/// Keep partial results local. If the system cannot provide the whole
/// directory the caller can discard them and use individual reads.
pub(super) fn fold<T: Default>(
    dir: &Path,
    buffer: &mut Vec<u8>,
    add: impl Fn(&mut T, &OsStr, io::Result<DiskMetadata>) -> Option<()>,
) -> Option<T> {
    records(dir, buffer, COMMON, FILE, |result, record| {
        let (name, metadata) = decode(dir, record)?;
        add(result, name, metadata)
    })
}

/// For directories containing many build products, request only the name
/// and length of the data fork. This layout has no device or timestamps.
pub(super) fn lengths<T: Default>(
    dir: &Path,
    buffer: &mut Vec<u8>,
    add: impl Fn(&mut T, &OsStr, u64) -> Option<()>,
) -> Option<T> {
    let common = libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_NAME;
    let file = libc::ATTR_FILE_DATALENGTH;
    records(dir, buffer, common, file, |result, record| {
        if word(record, 4)? != common || word(record, 16)? != file {
            return None;
        }
        add(result, name(record)?, wide(record, 32)?)
    })
}

pub(super) fn stats(
    dir: &Path,
    buffer: &mut Vec<u8>,
    mut visit: impl FnMut(&OsStr, Option<FileStat>) -> Option<()>,
) -> Option<()> {
    let common = COMMON
        | libc::ATTR_CMN_CHGTIME
        | libc::ATTR_CMN_OWNERID
        | libc::ATTR_CMN_GRPID
        | libc::ATTR_CMN_ACCESSMASK;
    records(
        dir,
        buffer,
        common,
        libc::ATTR_FILE_DATALENGTH,
        |(), record| {
            // An error changes the offset of the name reference.
            if word(record, 4)? != common {
                return None;
            }
            let sample =
                if word(record, 36)? == 1 && word(record, 16)? == libc::ATTR_FILE_DATALENGTH {
                    // Fixed fields in attribute order, with 4-byte alignment.
                    let time = |offset| {
                        let secs = u64::try_from(wide(record, offset)? as i64).ok()?;
                        let nanos = u32::try_from(wide(record, offset + 8)?).ok()?;
                        std::time::UNIX_EPOCH.checked_add(Duration::new(secs, nanos))
                    };
                    Some(FileStat {
                        dev: word(record, 32)? as i32 as u64,
                        modified: time(40)?,
                        changed: time(56)?,
                        uid: word(record, 72)?,
                        gid: word(record, 76)?,
                        owner_execute: word(record, 80)? & u32::from(libc::S_IXUSR) != 0,
                        ino: wide(record, 84)?,
                        len: wide(record, 92)?,
                    })
                } else {
                    None
                };
            visit(name(record)?, sample)
        },
    )
}

fn records<T: Default>(
    dir: &Path,
    buffer: &mut Vec<u8>,
    common: u32,
    file_attrs: u32,
    mut add: impl FnMut(&mut T, &[u8]) -> Option<()>,
) -> Option<T> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
        .ok()?;
    let mut attrs = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: common | ATTR_CMN_ERROR,
        volattr: 0,
        dirattr: 0,
        fileattr: file_attrs,
        forkattr: 0,
    };
    buffer.resize(64 * 1024, 0);
    let mut result = T::default();
    loop {
        // SAFETY: file is open and both writable buffers live through the call.
        let count = unsafe {
            libc::getattrlistbulk(
                file.as_raw_fd(),
                std::ptr::from_mut(&mut attrs).cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                0,
            )
        };
        if count < 0 {
            return None;
        }
        if count == 0 {
            return Some(result);
        }
        let mut rest = buffer.as_slice();
        for _ in 0..count {
            let size = word(rest, 0)? as usize;
            let (record, tail) = rest.split_at_checked(size)?;
            add(&mut result, record)?;
            rest = tail;
        }
    }
}

fn word(record: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(*record.get(offset..)?.first_chunk()?))
}

fn wide(record: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_ne_bytes(*record.get(offset..)?.first_chunk()?))
}

fn name(record: &[u8]) -> Option<&OsStr> {
    let offset = 24 + word(record, 24)? as usize;
    let length = word(record, 28)? as usize;
    let raw = record.get(offset..)?.get(..length)?.strip_suffix(&[0])?;
    Some(OsStr::from_bytes(raw))
}

fn decode<'a>(dir: &Path, record: &'a [u8]) -> Option<(&'a OsStr, io::Result<DiskMetadata>)> {
    // Length, five returned bitmaps, name reference. An error bit or a
    // missing common field changes the layout: use read_dir for this directory.
    if word(record, 4)? != COMMON {
        return None;
    }
    let name = name(record)?;
    // Only use bulk sizes for VREG (sys/vnode.h). APFS directory link counts
    // differ from lstat, and a mount reports its covered directory's device.
    if word(record, 36)? != 1 || word(record, 16)? != FILE {
        let metadata = fs::symlink_metadata(dir.join(name)).map(|meta| DiskMetadata::from(&meta));
        return Some((name, metadata));
    }
    // Common attributes in bit order: device, type, timespec, file ID.
    // File attributes: link count, allocated size, length of the data fork.
    let dev = word(record, 32)? as i32 as u64;
    let seconds = wide(record, 40)? as i64;
    let nanos = u32::try_from(wide(record, 48)?).ok()?;
    let modified = if seconds < 0 {
        Duration::ZERO
    } else {
        Duration::new(seconds as u64, nanos)
    };
    let disk = FileDiskInfo {
        disk_bytes: wide(record, 68)?,
        hardlink: Some((dev, wide(record, 56)?, u64::from(word(record, 64)?))),
        fs_id: Some(dev),
    };
    let metadata = DiskMetadata {
        kind: EntryType::File,
        disk,
        len: wide(record, 76)?,
        modified,
    };
    Some((name, Ok(metadata)))
}

#[test]
fn bulk_stats_match_individual_reads_across_batches() {
    use std::collections::HashSet;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for i in 0..800 {
        fs::write(dir.join(format!("file-{i}")), []).unwrap();
    }
    let file = dir.join("file-0");
    fs::hard_link(&file, dir.join("twin")).unwrap();
    fs::write(file.join("..namedfork/rsrc"), [7; 8193]).unwrap();
    fs::create_dir(dir.join("sub")).unwrap();
    symlink(&file, dir.join("link")).unwrap();
    symlink("missing", dir.join("dangling")).unwrap();
    let mut reader = super::DiskReader::default();
    // A writer can still have the file open while another worktree advances.
    let writer = File::options().write(true).open(&file).unwrap();
    for (mode, len) in [(0o651, 3), (0o744, (1_u64 << 32) + 3)] {
        writer.set_len(len).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        let mut names: HashSet<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        reader
            .visit_stats(dir, |name, stat| {
                assert!(names.remove(name));
                let m = fs::symlink_metadata(dir.join(name)).unwrap();
                assert_eq!(stat.is_some(), m.is_file(), "{name:?}");
                if let Some(s) = stat {
                    assert_eq!(
                        (s.dev, s.ino, s.uid, s.gid),
                        (m.dev(), m.ino(), m.uid(), m.gid())
                    );
                    assert_eq!((s.len, s.owner_execute), (m.len(), m.mode() & 0o100 != 0));
                    assert_eq!(s.modified, m.modified().unwrap());
                    assert_eq!(
                        s.changed,
                        std::time::UNIX_EPOCH
                            + Duration::new(m.ctime() as u64, m.ctime_nsec() as u32)
                    );
                }
                Some(())
            })
            .unwrap();
        assert!(names.is_empty());
    }
    let mut count = 0;
    assert!(
        reader
            .visit_stats(dir, |_, _| {
                count += 1;
                (count < 2).then_some(())
            })
            .is_none()
    );
    assert_eq!(count, 2);
}

#[test]
fn bulk_read_counts_the_resource_fork_but_reports_the_data_length() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("fork");
    fs::write(&file, b"abc").unwrap();
    fs::write(file.join("..namedfork/rsrc"), [7; 8193]).unwrap();
    let expected = DiskMetadata::from(&fs::symlink_metadata(&file).unwrap());
    let mut entries = read(dir.path(), &mut Vec::new()).expect("macOS bulk read");
    assert_eq!(entries.len(), 1);
    let entry = entries.pop().unwrap();
    assert_eq!(entry.name, "fork");
    assert_eq!(entry.metadata.unwrap(), expected);
}

#[test]
fn bulk_lengths_read_names_and_data_forks_and_drop_partial_results() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.d");
    fs::write(&file, b"abc").unwrap();
    fs::write(file.join("..namedfork/rsrc"), [7; 8193]).unwrap();
    fs::write(dir.path().join("b.o"), b"hello").unwrap();
    let mut reader = super::DiskReader::default();
    let mut entries = reader
        .bulk_lengths(dir.path(), |entries: &mut Vec<_>, name, len| {
            entries.push((name.to_owned(), len));
            Some(())
        })
        .expect("macOS bulk lengths");
    entries.sort();
    assert_eq!(entries, [("a.d".into(), 3), ("b.o".into(), 5)]);
    let rejected = reader.bulk_lengths(dir.path(), |count: &mut usize, _, _| {
        *count += 1;
        (*count < 2).then_some(())
    });
    assert_eq!(rejected, None);
}
