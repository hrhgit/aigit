//! FSEvents can suggest what changed. Only an independent walk can certify
//! this round. Keep all Darwin paths, event flags and C lifetimes here.
use super::{Changes, Roots};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, OsStr, c_char, c_void};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::ptr::null_mut;

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Cursor {
    history: [u8; 16],
    position: u64,
    inode: u64,
    device: i32,
}

impl Cursor {
    fn precedes(&self, now: &Self) -> bool {
        self.device == now.device
            && self.inode == now.inode
            && self.history == now.history
            && self.position > 0
            && self.position <= now.position
    }
}

type Ref = *mut c_void;
type Callback = unsafe extern "C" fn(Ref, Ref, usize, Ref, *const u32, *const u64);

#[repr(C)]
struct Context {
    version: isize,
    info: Ref,
    retain: Ref,
    release: Ref,
    describe: Ref,
}

#[repr(C)]
struct Uuid([u8; 16]);

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn FSEventsGetCurrentEventId() -> u64;
    fn FSEventsCopyUUIDForDevice(device: i32) -> Ref;
    fn FSEventStreamCreateRelativeToDevice(
        allocator: Ref,
        callback: Callback,
        context: *mut Context,
        device: i32,
        paths: Ref,
        since: u64,
        latency: f64,
        flags: u32,
    ) -> Ref;
    fn FSEventStreamScheduleWithRunLoop(stream: Ref, run_loop: Ref, mode: Ref);
    fn FSEventStreamStart(stream: Ref) -> u8;
    fn FSEventStreamFlushAsync(stream: Ref) -> u64;
    fn FSEventStreamFlushSync(stream: Ref);
    fn FSEventStreamStop(stream: Ref);
    fn FSEventStreamInvalidate(stream: Ref);
    fn FSEventStreamRelease(stream: Ref);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: Ref);
    fn CFUUIDGetUUIDBytes(uuid: Ref) -> Uuid;
    fn CFStringCreateWithFileSystemRepresentation(allocator: Ref, path: *const c_char) -> Ref;
    fn CFArrayCreate(allocator: Ref, values: *const Ref, count: isize, callbacks: Ref) -> Ref;
    fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
    fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
    fn CFNumberGetValue(number: Ref, kind: isize, value: *mut i64) -> u8;
    fn CFStringGetMaximumSizeOfFileSystemRepresentation(string: Ref) -> isize;
    fn CFStringGetFileSystemRepresentation(string: Ref, buffer: *mut c_char, size: isize) -> u8;
    fn CFRunLoopRunInMode(mode: Ref, seconds: f64, return_after_source: u8) -> i32;
    fn CFRunLoopGetCurrent() -> Ref;
    static kCFRunLoopDefaultMode: Ref;
}

fn usage_us(who: libc::c_int) -> u64 {
    // SAFETY: getrusage initializes usage on success.
    let mut usage = std::mem::MaybeUninit::uninit();
    if unsafe { libc::getrusage(who, usage.as_mut_ptr()) } != 0 {
        return 0;
    }
    let usage = unsafe { usage.assume_init() };
    [usage.ru_utime, usage.ru_stime]
        .iter()
        .map(|t| (t.tv_sec * 1_000_000 + i64::from(t.tv_usec)) as u64)
        .sum()
}

pub(super) fn time_us() -> u64 {
    usage_us(libc::RUSAGE_SELF) + usage_us(libc::RUSAGE_CHILDREN)
}

// These two timers overlap. Only discovery launches subprocesses.
pub(super) fn thread_us() -> u64 {
    let mut t = std::mem::MaybeUninit::uninit();
    // SAFETY: clock_gettime initializes t on success.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, t.as_mut_ptr()) } != 0 {
        return 0;
    }
    let t = unsafe { t.assume_init() };
    (t.tv_sec * 1_000_000 + t.tv_nsec / 1_000) as u64
}

pub(super) fn discovery_us() -> u64 {
    thread_us() + usage_us(libc::RUSAGE_CHILDREN)
}

fn uuid(device: i32) -> Option<[u8; 16]> {
    // SAFETY: Copy returns a retained UUID or null. Get returns a by-value copy.
    unsafe {
        let id = FSEventsCopyUUIDForDevice(device);
        if id.is_null() {
            return None;
        }
        let bytes = CFUUIDGetUUIDBytes(id).0;
        CFRelease(id);
        Some(bytes)
    }
}

fn relative(root: &Path, device: i32) -> Option<PathBuf> {
    let path = CString::new(root.as_os_str().as_bytes()).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: path is a terminated filesystem string. On success statfs
    // fills the whole struct, including the terminated mount path.
    if unsafe { libc::statfs(path.as_ptr(), info.as_mut_ptr()) } != 0 {
        return None;
    }
    let info = unsafe { info.assume_init() };
    let name = unsafe { CStr::from_ptr(info.f_mntonname.as_ptr()) };
    let mount = Path::new(OsStr::from_bytes(name.to_bytes()));
    let rel = root.strip_prefix(mount).ok().or_else(|| {
        // The writable Data volume is also reachable via firmlinks such as /Users.
        (mount == Path::new("/System/Volumes/Data"))
            .then(|| root.strip_prefix("/").ok())
            .flatten()
    })?;
    let actual = fs::symlink_metadata(mount.join(rel)).ok()?;
    let expected = fs::symlink_metadata(root).ok()?;
    (actual.dev() as i32 == device && actual.ino() == expected.ino()).then(|| rel.to_owned())
}

const SUBTREE: u32 = 0x01;
const DROPPED: u32 = 0x02 | 0x04;
const WRAPPED: u32 = 0x08;
const HISTORY_DONE: u32 = 0x10;
const ROOT_CHANGED: u32 = 0x20;
const MOUNT_CHANGED: u32 = 0x40 | 0x80;
const RENAME: u32 = 0x800;
const FILE: u32 = 0x10000;
const DIRECTORY: u32 = 0x20000;
const LINK: u32 = 0x40000;
const HARDLINK: u32 = 0x00100000 | 0x00200000;
const CF_TYPES: u32 = 0x01;
const EXTENDED_DATA: u32 = 0x40;
const FILE_EVENTS: u32 = 0x10;
const WATCH_ROOT: u32 = 0x04;

struct Batch<'a> {
    device: u64,
    root: &'a Path,
    relative: &'a Path,
    changes: Changes,
    complete: bool,
}

impl Batch<'_> {
    fn add(&mut self, path: &Path, flags: u32, id: Option<u64>) {
        if flags & (DROPPED | WRAPPED | ROOT_CHANGED | MOUNT_CHANGED) != 0 {
            self.changes.invalidate("stream_gap");
        }
        // An alias can turn a previously unique file into a shared one.
        // The old name may be in a different worktree on this volume.
        if flags & HARDLINK != 0 {
            match id {
                Some(i) if i != 0 => {
                    self.changes.aliases.insert((self.device, i));
                }
                _ => self.changes.unknown_alias = true,
            }
        }
        if flags & HISTORY_DONE != 0 {
            self.complete = true;
            return;
        }
        let relative = path.strip_prefix("/").unwrap_or(path);
        let Ok(suffix) = relative.strip_prefix(self.relative) else {
            self.changes.invalidate("ambiguous_path");
            return;
        };
        if suffix
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            self.changes.invalidate("ambiguous_path");
            return;
        }
        self.changes.events += 1;
        let item = self.root.join(suffix);
        if let Some(parent) = item.parent() {
            self.changes.dirs.insert(parent.to_owned());
        }
        // With coalesced directory-only history the supplied path can stand
        // for a whole subtree. Renamed directories include all old children.
        if flags & SUBTREE != 0
            || flags & (FILE | LINK | DIRECTORY) == 0
            || flags & DIRECTORY != 0 && flags & RENAME != 0
        {
            self.changes.trees.insert(item);
        } else if flags & DIRECTORY != 0 {
            self.changes.dirs.insert(item);
        }
    }
}

/// Extended events carry the old file identity even when a temporary
/// hardlink has already disappeared. Failure to decode widens the scan.
unsafe extern "C" fn collect(
    _: Ref,
    info: Ref,
    n: usize,
    events: Ref,
    flags: *const u32,
    _: *const u64,
) {
    // SAFETY: the stream runs on this thread's run loop only. With CF types
    // and extended data the service lends us n dictionaries and n flags.
    // The two key strings are owned for the duration of this batch.
    unsafe {
        let batch = &mut *info.cast::<Batch<'_>>();
        let path_key = CFStringCreateWithFileSystemRepresentation(null_mut(), c"path".as_ptr());
        let id_key = CFStringCreateWithFileSystemRepresentation(null_mut(), c"fileID".as_ptr());
        let mut buf = Vec::new();
        for i in 0..n {
            let flag = *flags.add(i);
            if flag & HISTORY_DONE != 0 {
                batch.add(Path::new(""), flag, None);
                continue;
            }
            if path_key.is_null() || id_key.is_null() {
                batch.changes.invalidate("incomplete_history");
                continue;
            }
            let item = CFArrayGetValueAtIndex(events, i as isize);
            let key = CFDictionaryGetValue(item, path_key);
            let mut id = None;
            if flag & HARDLINK != 0 {
                let number = CFDictionaryGetValue(item, id_key);
                let mut value = 0;
                // kCFNumberSInt64Type
                if !number.is_null() && CFNumberGetValue(number, 4, &mut value) != 0 {
                    id = Some(value as u64);
                }
            }
            if key.is_null() {
                batch.changes.invalidate("ambiguous_path");
                continue;
            }
            let size = CFStringGetMaximumSizeOfFileSystemRepresentation(key);
            buf.resize(size.max(0) as usize, 0);
            if size <= 0 || CFStringGetFileSystemRepresentation(key, buf.as_mut_ptr(), size) == 0 {
                batch.changes.invalidate("ambiguous_path");
                continue;
            }
            let name = CStr::from_ptr(buf.as_ptr()).to_bytes();
            batch.add(Path::new(OsStr::from_bytes(name)), flag, id);
        }
        if !path_key.is_null() {
            CFRelease(path_key);
        }
        if !id_key.is_null() {
            CFRelease(id_key);
        }
    }
}

fn replay(device: i32, since: u64, batch: &mut Batch<'_>, check: Option<&mut Check<'_>>) -> bool {
    let Ok(name) = CString::new(batch.relative.as_os_str().as_bytes()) else {
        return false;
    };
    let (root, volume) = (batch.root, batch.device);
    let mut context = Context {
        version: 0,
        info: std::ptr::from_mut(batch).cast(),
        retain: null_mut(),
        release: null_mut(),
        describe: null_mut(),
    };
    // SAFETY: string outlives the non-retaining one-element CFArray. Both
    // outlive the stream. Flush runs callbacks on this thread. We stop and
    // invalidate before returning the borrowed batch to the caller.
    unsafe {
        let string = CFStringCreateWithFileSystemRepresentation(null_mut(), name.as_ptr());
        if string.is_null() {
            return false;
        }
        let paths = CFArrayCreate(null_mut(), &string, 1, null_mut());
        if paths.is_null() {
            CFRelease(string);
            return false;
        }
        let stream = FSEventStreamCreateRelativeToDevice(
            null_mut(),
            collect,
            &mut context,
            device,
            paths,
            since,
            0.0,
            FILE_EVENTS | WATCH_ROOT | CF_TYPES | EXTENDED_DATA,
        );
        let mut started = false;
        if !stream.is_null() {
            FSEventStreamScheduleWithRunLoop(stream, CFRunLoopGetCurrent(), kCFRunLoopDefaultMode);
            started = FSEventStreamStart(stream) != 0;
            if started {
                if let Some(check) = check {
                    // Real accounting independently measures every candidate.
                    // Process already delivered hints after doing that work.
                    // Never wait for a notification to establish correctness.
                    FSEventStreamFlushAsync(stream);
                    check(root, volume);
                    CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.0, 0);
                } else {
                    // Diagnostic replay needs the full history barrier.
                    FSEventStreamFlushSync(stream);
                }
                FSEventStreamStop(stream);
            }
            FSEventStreamInvalidate(stream);
            FSEventStreamRelease(stream);
        }
        CFRelease(paths);
        CFRelease(string);
        started
    }
}

pub(super) type Check<'a> = dyn FnMut(&Path, u64) + 'a;

fn changes(
    root: &Path,
    old: Option<&Cursor>,
    device: i32,
    inode: u64,
    check: Option<&mut Check<'_>>,
) -> (Option<Cursor>, Changes) {
    let Some(history) = uuid(device) else {
        return (None, Changes::gap("no_history"));
    };
    let Some(relative) = relative(root, device) else {
        return (None, Changes::gap("unknown_mount"));
    };
    // SAFETY: a global event boundary taken before any directory is read.
    let position = unsafe { FSEventsGetCurrentEventId() };
    let next = Cursor {
        history,
        position,
        inode,
        device,
    };
    let Some(old) = old else {
        return (Some(next), Changes::gap("cold"));
    };
    if !old.precedes(&next) {
        return (Some(next), Changes::gap("root_or_history_changed"));
    }
    let mut batch = Batch {
        device: device as u64,
        root,
        relative: &relative,
        changes: Changes::default(),
        complete: false,
    };
    let verified = check.is_some();
    if !replay(device, old.position, &mut batch, check) || uuid(device) != Some(history) {
        return (None, Changes::gap("incomplete_history"));
    }
    if !batch.complete {
        if !verified {
            return (None, Changes::gap("incomplete_history"));
        }
        batch.changes.partial = true;
    }
    (Some(next), batch.changes)
}

type Observations = BTreeMap<PathBuf, Changes>;

/// A relative stream accepts a single path. A parent on the same volume
/// already includes its nested roots (in particular a checkout's .git).
pub(super) fn observe(
    roots: &BTreeSet<PathBuf>,
    old: &Roots,
    mut check: Option<&mut Check<'_>>,
) -> (Roots, Observations) {
    let mut next = Roots::new();
    let mut observations = Observations::new();
    let mut devices = BTreeMap::new();
    let mut shared = BTreeSet::new();
    for root in roots {
        let Some(meta) = fs::symlink_metadata(root).ok().filter(|m| m.is_dir()) else {
            observations.insert(root.clone(), Changes::gap("missing_root"));
            continue;
        };
        let device = meta.dev() as i32;
        if root.ancestors().skip(1).find_map(|p| devices.get(p)) == Some(&device) {
            continue;
        }
        let (cursor, changes) = changes(
            root,
            old.get(root),
            device,
            meta.ino(),
            check.as_deref_mut(),
        );
        if let Some(cursor) = cursor {
            next.insert(root.clone(), cursor);
        }
        if changes.unknown_alias {
            shared.insert(device);
        }
        observations.insert(root.clone(), changes);
        devices.insert(root.clone(), device);
    }
    for (root, device) in devices {
        if shared.contains(&device)
            && let Some(c) = observations.get_mut(&root)
            && c.gap.is_none()
        {
            c.invalidate("hardlink");
        }
    }
    (next, observations)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch() -> Batch<'static> {
        Batch {
            device: 7,
            root: Path::new("/vol/work"),
            relative: Path::new("work"),
            changes: Changes::default(),
            complete: false,
        }
    }

    #[test]
    fn file_parent_rename_both_ends_and_incomplete_subtree() {
        let mut b = batch();
        b.add(Path::new("work/a/file"), FILE, None);
        assert!(b.changes.dirty(Path::new("/vol/work/a")));
        assert!(!b.changes.dirty(Path::new("/vol/work/a/deep")));
        for name in ["work/a/from", "work/b/to"] {
            b.add(Path::new(name), DIRECTORY | RENAME, None);
            let dir = Path::new("/vol").join(name);
            assert!(b.changes.dirty(dir.parent().unwrap()));
            assert!(b.changes.dirty(&dir.join("sub/dir")));
        }
        b.add(Path::new("/work/c"), SUBTREE, None);
        assert!(b.changes.dirty(Path::new("/vol/work/c/leaf")));
        assert!(!b.changes.dirty(Path::new("/vol/work/c2")));
        assert!(!b.complete);
        b.add(Path::new(""), HISTORY_DONE, None);
        assert!(b.complete);
        assert_eq!(b.changes.events, 4);
    }

    #[test]
    fn a_gap_or_unresolvable_path_invalidates_the_whole_scope() {
        for flags in [2, 4, WRAPPED, ROOT_CHANGED, 0x40, 0x80] {
            let mut b = batch();
            b.add(Path::new("work/new"), flags, None);
            assert!(b.changes.dirty(Path::new("/vol/work/old/sub")));
        }
        let mut links = batch();
        links.add(Path::new("work/alias"), HARDLINK | FILE, Some(42));
        assert!(links.changes.aliases.contains(&(7, 42)));
        links.add(Path::new("work/alias2"), HARDLINK | FILE, None);
        assert!(links.changes.unknown_alias);
        for path in ["sibling", "work/../elsewhere"] {
            let mut b = batch();
            b.add(Path::new(path), FILE, None);
            assert_eq!(b.changes.gap, Some("ambiguous_path"));
        }
    }

    #[test]
    fn wrong_volume_root_history_or_sequence_requires_a_rebuild() {
        let old = Cursor {
            device: 1,
            inode: 2,
            position: 3,
            history: [0; 16],
        };
        assert!(old.precedes(&Cursor {
            position: 9,
            ..old.clone()
        }));
        for new in [
            Cursor {
                device: 2,
                ..old.clone()
            },
            Cursor {
                inode: 3,
                ..old.clone()
            },
            Cursor {
                position: 2,
                ..old.clone()
            },
            Cursor {
                history: [1; 16],
                ..old.clone()
            },
        ] {
            assert!(!old.precedes(&new));
        }
    }
}
