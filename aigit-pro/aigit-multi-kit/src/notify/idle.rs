//! 回执到达时先看已经就绪的变化。只有确实空闲才登记系统通知，登记后再核对，
//! 覆盖检查与睡眠之间的写入。通知只负责唤醒，引用表仍经 Git 读取。
use super::{FileStamp, RefWatch};
use std::io::{self, PipeReader};
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::time::Duration;

impl RefWatch {
    // 版本引用只有 <change>/<commit> 两级。根目录变化才重新枚举，空目录也要登记。
    pub(super) fn draft_dirs(
        &mut self,
        root: &Path,
        scanned: &mut Option<FileStamp>,
    ) -> io::Result<()> {
        let stamp = self.files[root];
        if *scanned == stamp {
            return Ok(());
        }
        *scanned = stamp;
        self.files.retain(|path, _| path.parent() != Some(root));
        let entries = match std::fs::read_dir(root) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        for entry in entries {
            let entry = entry?;
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => self.add(entry.path()),
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn directories(&self) -> io::Result<std::collections::BTreeSet<&Path>> {
        let mut dirs = std::collections::BTreeSet::new();
        for path in self.files.keys() {
            // packed-refs 和 tables.list 由 Git 整份换名。目录未创建时观察最近的父目录。
            let dir = path
                .ancestors()
                .find(|p| p.is_dir())
                .ok_or(io::ErrorKind::NotFound)?;
            dirs.insert(dir);
        }
        Ok(dirs)
    }
}

pub(super) fn wait(watch: &mut RefWatch, closed: &PipeReader, received: &Receiver<()>) -> bool {
    while !watch.changed() {
        if let Err(TryRecvError::Disconnected) = received.try_recv() {
            return false;
        }
        // 系统不支持或监听资源不足时沿用原来的 250ms 间隔。
        match sleep(watch, closed) {
            Ok(true) => return true,
            Ok(false) => continue,
            Err(_) => {
                if let Err(RecvTimeoutError::Disconnected) =
                    received.recv_timeout(Duration::from_millis(250))
                {
                    return false;
                }
            }
        }
    }
    true
}

#[cfg(target_os = "macos")]
fn sleep(watch: &mut RefWatch, closed: &PipeReader) -> io::Result<bool> {
    use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent, Kqueue};
    use std::os::fd::AsRawFd;

    let queue = Kqueue::new()?;
    let eof = KEvent::new(
        closed.as_raw_fd() as usize,
        EventFilter::EVFILT_READ,
        EvFlags::EV_ADD,
        FilterFlag::empty(),
        0,
        0,
    );
    let mut events = vec![eof];
    let mut handles = Vec::new();
    for dir in watch.directories()? {
        let file = std::fs::File::open(dir)?;
        events.push(KEvent::new(
            file.as_raw_fd() as usize,
            EventFilter::EVFILT_VNODE,
            EvFlags::EV_ADD,
            FilterFlag::NOTE_WRITE | FilterFlag::NOTE_DELETE | FilterFlag::NOTE_RENAME,
            0,
            0,
        ));
        handles.push(file);
    }
    queue.kevent(&events, &mut [], None)?;
    if watch.changed() {
        return Ok(true);
    }
    queue.kevent(&[], &mut [eof], None)?;
    Ok(false)
}

#[cfg(target_os = "linux")]
fn sleep(watch: &mut RefWatch, closed: &PipeReader) -> io::Result<bool> {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use nix::sys::inotify::{AddWatchFlags as Mask, InitFlags, Inotify};
    use std::os::fd::AsFd;

    let queue = Inotify::init(InitFlags::IN_CLOEXEC)?;
    for dir in watch.directories()? {
        queue.add_watch(
            dir,
            Mask::IN_CREATE
                | Mask::IN_DELETE
                | Mask::IN_MOVE
                | Mask::IN_DELETE_SELF
                | Mask::IN_MOVE_SELF
                | Mask::IN_CLOSE_WRITE,
        )?;
    }
    if watch.changed() {
        return Ok(true);
    }
    let mut fds = [
        PollFd::new(closed.as_fd(), PollFlags::POLLIN),
        PollFd::new(queue.as_fd(), PollFlags::POLLIN),
    ];
    poll(&mut fds, PollTimeout::NONE)?;
    Ok(false)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn sleep(_: &mut RefWatch, _: &PipeReader) -> io::Result<bool> {
    Err(io::ErrorKind::Unsupported.into())
}

#[test]
fn empty_draft_directory_is_watched_until_removed() {
    let dir = std::env::temp_dir().join(format!("aigit-watch-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let mut watch = RefWatch::new(&dir, &["refs/aigit/v/"]);
    let initial = watch.files.len();
    let root = dir.join("refs/aigit/v");
    let group = root.join("late");
    let mut scanned = None;
    let mut refresh = |count| {
        assert!(watch.changed());
        watch.draft_dirs(&root, &mut scanned).unwrap();
        assert_eq!(watch.files.len(), count);
        assert!(!watch.changed());
    };
    std::fs::create_dir_all(&group).unwrap();
    refresh(initial + 1);
    std::fs::write(group.join("tip"), "v").unwrap();
    refresh(initial + 1);
    std::fs::remove_dir_all(group).unwrap();
    refresh(initial);
    std::fs::remove_dir_all(dir).unwrap();
}
