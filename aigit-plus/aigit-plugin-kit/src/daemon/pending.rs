//! 同一目录有一项可重复核对的工作。只合并启动请求，真正的工作由调用者重读。
use crate::fsutil::FileLock;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// 发送方先标记再检查锁，执行者持锁取走标记，放锁后再看一次。
/// 需要中断恢复时，先记下正在执行或确保下次可从事实重算。
pub struct Pending(PathBuf);

impl Pending {
    pub fn new(dir: &Path) -> Self {
        Self(dir.join("pending"))
    }

    pub fn mark(&self) -> io::Result<()> {
        match File::create_new(&self.0) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// 取走本轮能覆盖的请求后才开始读取工作内容。
    pub fn take(&self, _worker: &FileLock) -> io::Result<bool> {
        match fs::remove_file(&self.0) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn exists(&self) -> bool {
        self.0.exists()
    }

    /// 检查前先放锁。否则最后一次请求可能看到锁忙，却没有执行者接手。
    pub fn release(&self, worker: FileLock) -> bool {
        drop(worker);
        self.exists()
    }
}

#[cfg(test)]
mod tests {
    use super::Pending;
    use crate::fsutil::try_lock_exclusive;

    #[test]
    fn coalesces_marks_and_keeps_the_next_round() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker.lock");
        let pending = Pending::new(dir.path());
        let sender = Pending::new(dir.path());
        sender.mark().unwrap();
        sender.mark().unwrap();
        let lock = try_lock_exclusive(&path).unwrap().unwrap();
        assert!(pending.take(&lock).unwrap());
        assert!(!pending.take(&lock).unwrap());
        sender.mark().unwrap();
        assert!(try_lock_exclusive(&path).unwrap().is_none());
        assert!(pending.release(lock));
        let next = try_lock_exclusive(&path).unwrap().unwrap();
        assert!(pending.take(&next).unwrap());
        assert!(!pending.release(next));
    }
}
