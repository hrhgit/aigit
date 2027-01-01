//! A wakeup hint for readers with their own authoritative change cursor.
//! Arm before reading. After a wake, re-open by name before checking again:
//! the writer may have replaced the file. A timeout also requires a check
//! because mapped writes need not generate filesystem events.
use std::io;
use std::path::Path;
use std::time::Duration;

pub struct FileWatch {
    #[cfg(target_os = "macos")]
    queue: nix::sys::event::Kqueue,
    #[cfg(target_os = "macos")]
    file: std::fs::File,
    #[cfg(target_os = "linux")]
    queue: nix::sys::inotify::Inotify,
}

#[cfg(target_os = "macos")]
impl FileWatch {
    fn interest(file: &std::fs::File) -> nix::sys::event::KEvent {
        use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent};
        use std::os::fd::AsRawFd;
        KEvent::new(
            file.as_raw_fd() as usize,
            EventFilter::EVFILT_VNODE,
            EvFlags::EV_ADD | EvFlags::EV_ONESHOT,
            FilterFlag::NOTE_WRITE | FilterFlag::NOTE_DELETE | FilterFlag::NOTE_RENAME,
            0,
            0,
        )
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        let file = std::fs::File::open(path)?;
        let queue = nix::sys::event::Kqueue::new()?;
        queue.kevent(&[Self::interest(&file)], &mut [], None)?;
        Ok(Self { queue, file })
    }

    pub fn wait(&self, timeout: Duration) -> io::Result<bool> {
        let timeout = libc::timespec {
            tv_sec: timeout
                .as_secs()
                .try_into()
                .map_err(|_| io::ErrorKind::InvalidInput)?,
            tv_nsec: timeout.subsec_nanos().into(),
        };
        Ok(self
            .queue
            .kevent(&[], &mut [Self::interest(&self.file)], Some(timeout))?
            != 0)
    }
}

#[cfg(target_os = "linux")]
impl FileWatch {
    pub fn open(path: &Path) -> io::Result<Self> {
        use nix::sys::inotify::{AddWatchFlags as Mask, InitFlags, Inotify};
        let queue = Inotify::init(InitFlags::IN_CLOEXEC)?;
        queue.add_watch(
            path,
            Mask::IN_MODIFY | Mask::IN_DELETE_SELF | Mask::IN_MOVE_SELF,
        )?;
        Ok(Self { queue })
    }

    pub fn wait(&self, timeout: Duration) -> io::Result<bool> {
        use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
        use std::os::fd::AsFd;
        let mut fds = [PollFd::new(self.queue.as_fd(), PollFlags::POLLIN)];
        let timeout = PollTimeout::try_from(timeout).map_err(|_| io::ErrorKind::InvalidInput)?;
        Ok(poll(&mut fds, timeout)? != 0)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
impl FileWatch {
    pub fn open(_: &Path) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn wait(&self, _: Duration) -> io::Result<bool> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[test]
fn change_between_registration_and_wait_is_observed() {
    use std::io::Write;
    let mut file = tempfile::NamedTempFile::new().unwrap();
    let watch = FileWatch::open(file.path()).unwrap();
    assert!(!watch.wait(Duration::ZERO).unwrap());
    file.write_all(b"change").unwrap();
    assert!(watch.wait(Duration::from_secs(1)).unwrap());
}
