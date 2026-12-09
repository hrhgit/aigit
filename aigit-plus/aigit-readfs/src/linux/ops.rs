//! 内核的每种请求：照原样转给原目录里的同一个路径，顺手记一笔。

use super::fs::{Fs, OpenDir, check_rc, cstr, errno};
use crate::record::Kind;
use fuser::{
    Errno, FileHandle, Filesystem, FopenFlags, Generation, INodeNo, InitFlags, KernelConfig,
    LockOwner, OpenAccMode, OpenFlags, RenameFlags, ReplyAttr, ReplyCreate, ReplyData,
    ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request, TimeOrNow,
    WriteFlags,
};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

/// 把 `Res` 回给内核：成功时调 `ok`，失败回错误码。
macro_rules! answer {
    ($reply:expr, $res:expr, |$v:pat_param| $ok:expr) => {
        match $res {
            Ok($v) => $ok,
            Err(e) => $reply.error(e),
        }
    };
}

impl Filesystem for Fs {
    fn init(&mut self, _req: &Request, config: &mut KernelConfig) -> std::io::Result<()> {
        let want = InitFlags::FUSE_ASYNC_READ
            | InitFlags::FUSE_BIG_WRITES
            | InitFlags::FUSE_PARALLEL_DIROPS
            | InitFlags::FUSE_MAX_PAGES
            | InitFlags::FUSE_ATOMIC_O_TRUNC;
        // 内核不支持的就不开，照样能用，只是慢些。
        let _ = config.add_capabilities(want);
        let _ = config.set_max_write(1 << 20);
        let _ = config.set_max_readahead(1 << 20);
        Ok(())
    }

    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let rel = match self.child(parent, name) {
            Ok(rel) => rel,
            Err(e) => return reply.error(e),
        };
        match self.layers.locate(&rel) {
            Ok((_, meta)) => {
                if !meta.is_dir() {
                    self.rec.note(Kind::Stat, &rel);
                }
                let ino = self.nodes.lookup(&rel);
                answer!(reply, Self::attr(ino, &meta), |a| reply.entry(
                    &self.ttl,
                    &a,
                    Generation(0)
                ));
            }
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    self.rec.note(Kind::Missing, &rel);
                }
                reply.error(errno(e));
            }
        }
    }

    fn forget(&self, _req: &Request, ino: INodeNo, nlookup: u64) {
        self.nodes.forget(ino.0, nlookup);
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, fh: Option<FileHandle>, reply: ReplyAttr) {
        // S6：带明确 `fh`（如 `fstat(fd)`）或已解绑句柄（`rel.is_none()`）直接读打开的句柄元数据，
        // 避免换下层后旧只读下层 fd 的 `fstat` 读成新下层属性，也让已解绑目录的 `fstat(dfd)` 正常返回。
        let rel = self.rel(ino).ok();
        let by_path = || {
            let r = rel.as_deref().ok_or(Errno::ENOENT)?;
            self.locate(r).map(|(_, m)| m)
        };
        let open_by_fh = fh.and_then(|fh| self.open_file(fh).ok());
        let open = open_by_fh.clone().or_else(|| {
            rel.is_none()
                .then(|| self.open_for_ino(ino.0, false))
                .flatten()
        });
        let meta = match open {
            Some(of) if open_by_fh.is_some() || !self.layers.is_cow() || of.on_upper => {
                of.file.metadata().map_err(errno)
            }
            Some(of) => by_path().or_else(|_| of.file.metadata().map_err(errno)),
            None => by_path().or_else(|e| self.dir_meta_for_ino(ino.0).ok_or(e)),
        };
        if let (Ok(m), Some(r)) = (&meta, &rel)
            && !m.is_dir()
        {
            self.rec.note(Kind::Stat, r);
        }
        answer!(reply, meta.and_then(|m| Self::attr(ino.0, &m)), |a| reply
            .attr(&self.ttl, &a));
    }

    fn setattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        fh: Option<FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<fuser::BsdFileFlags>,
        _kill_suid_gid: bool,
        reply: ReplyAttr,
    ) {
        let res = self.do_setattr(ino, mode, uid, gid, size, atime, mtime, fh);
        answer!(reply, res, |a| reply.attr(&self.ttl, &a));
    }

    fn readlink(&self, _req: &Request, ino: INodeNo, reply: ReplyData) {
        let res = self.rel(ino).and_then(|rel| {
            self.rec.note(Kind::Read, &rel);
            self.layers.read_link(&rel).map_err(errno)
        });
        answer!(reply, res, |t| reply.data(t.as_os_str().as_bytes()));
    }

    fn mknod(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        rdev: u32,
        _owner: fuser::Owner,
        reply: ReplyEntry,
    ) {
        let res = self.child(parent, name).and_then(|rel| {
            self.layers.create_entry(&rel, errno, |real| {
                let c = cstr(real)?;
                // SAFETY: `c` 是以 0 结尾的路径。
                check_rc(unsafe {
                    libc::mknod(c.as_ptr(), mode & !umask, libc::dev_t::from(rdev))
                })?;
                self.fix_mode(real, mode, umask)
            })?;
            self.rec.note(Kind::Written, &rel);
            Ok(rel)
        });
        answer!(reply, res, |rel| self.entry(&rel, reply));
    }

    fn mkdir(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        _owner: fuser::Owner,
        reply: ReplyEntry,
    ) {
        let res = self.child(parent, name).and_then(|rel| {
            self.layers.create_entry(&rel, errno, |real| {
                std::fs::DirBuilder::new()
                    .mode(mode)
                    .create(real)
                    .map_err(errno)?;
                self.fix_mode(real, mode, umask)
            })?;
            self.rec.note(Kind::Written, &rel);
            Ok(rel)
        });
        answer!(reply, res, |rel| self.entry(&rel, reply));
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let res = self.child(parent, name).and_then(|rel| {
            self.layers.remove_file(&rel).map_err(errno)?;
            self.nodes.remove(&rel);
            self.rec.note(Kind::Written, &rel);
            Ok(())
        });
        answer!(reply, res, |()| reply.ok());
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let res = self.child(parent, name).and_then(|rel| {
            self.layers.remove_dir(&rel).map_err(errno)?;
            self.nodes.remove(&rel);
            self.rec.note(Kind::Written, &rel);
            Ok(())
        });
        answer!(reply, res, |()| reply.ok());
    }

    fn symlink(
        &self,
        _req: &Request,
        parent: INodeNo,
        link_name: &OsStr,
        target: &Path,
        _owner: fuser::Owner,
        reply: ReplyEntry,
    ) {
        let res = self.child(parent, link_name).and_then(|rel| {
            self.layers.create_entry(&rel, errno, |real| {
                std::os::unix::fs::symlink(target, real).map_err(errno)
            })?;
            self.rec.note(Kind::Written, &rel);
            Ok(rel)
        });
        answer!(reply, res, |rel| self.entry(&rel, reply));
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        _owner: Option<fuser::Owner>,
        reply: ReplyEmpty,
    ) {
        let res = (|| {
            let from = self.child(parent, name)?;
            let to = self.child(newparent, newname)?;
            let allowed = RenameFlags::RENAME_NOREPLACE | RenameFlags::RENAME_EXCHANGE;
            let exchange = flags.contains(RenameFlags::RENAME_EXCHANGE);
            let noreplace = flags.contains(RenameFlags::RENAME_NOREPLACE);
            if !(flags - allowed).is_empty() || (exchange && noreplace) {
                return Err(Errno::EINVAL);
            }
            let moved = self
                .layers
                .rename(&from, &to, noreplace, exchange, |a, b| {
                    let a = std::ffi::CString::new(a.as_os_str().as_bytes())
                        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
                    let b = std::ffi::CString::new(b.as_os_str().as_bytes())
                        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
                    // SAFETY: 两个都是以 0 结尾的路径；renameat2 不认得的标志自己报 EINVAL。
                    let rc = unsafe {
                        libc::renameat2(
                            libc::AT_FDCWD,
                            a.as_ptr(),
                            libc::AT_FDCWD,
                            b.as_ptr(),
                            flags.bits(),
                        )
                    };
                    if rc == -1 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                })
                .map_err(errno)?;
            if moved {
                if exchange {
                    self.nodes.exchange(&from, &to);
                } else {
                    self.nodes.rename(&from, &to);
                }
            }
            self.rec.note(Kind::Written, &from);
            self.rec.note(Kind::Written, &to);
            Ok(())
        })();
        answer!(reply, res, |()| reply.ok());
    }

    fn link(
        &self,
        _req: &Request,
        ino: INodeNo,
        newparent: INodeNo,
        newname: &OsStr,
        reply: ReplyEntry,
    ) {
        let res = (|| {
            let from = self.rel(ino)?;
            let to = self.child(newparent, newname)?;
            self.layers
                .link(&from, &to, |a, b| std::fs::hard_link(a, b))
                .map_err(errno)?;
            self.rec.note(Kind::Written, &to);
            Ok(to)
        })();
        answer!(reply, res, |rel| self.entry(&rel, reply));
    }

    fn open(&self, _req: &Request, ino: INodeNo, flags: OpenFlags, _kill: bool, reply: ReplyOpen) {
        let writes = Self::writes(flags.0);
        let trunc = flags.0 & libc::O_TRUNC != 0;
        let writable = flags.acc_mode() != OpenAccMode::O_RDONLY;
        let res = self.rel(ino).and_then(|rel| {
            let fh =
                self.layers
                    .open_with(&rel, writes, trunc, errno, |real, on_upper, copied| {
                        let file = self.open_with(real, flags.0, None)?;
                        Ok(self.keep_file(ino, file, on_upper, writable, copied))
                    })?;
            self.note_open(&rel, flags.0);
            Ok(fh)
        });
        answer!(reply, res, |fh| reply.opened(fh, self.keep_cache()));
    }

    fn read(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let res = self.file(fh).and_then(|f| {
            let mut buf = vec![0u8; size as usize];
            let mut got = 0;
            while got < buf.len() {
                match f.read_at(&mut buf[got..], offset + got as u64) {
                    Ok(0) => break,
                    Ok(n) => got += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(Errno::from(e)),
                }
            }
            buf.truncate(got);
            Ok(buf)
        });
        answer!(reply, res, |buf| reply.data(&buf));
    }

    fn write(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let res = self
            .file(fh)
            .and_then(|f| f.write_all_at(data, offset).map_err(errno));
        answer!(reply, res, |()| reply.written(data.len() as u32));
    }

    fn flush(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _fh: FileHandle,
        _lo: LockOwner,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    fn release(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&fh.0);
        reply.ok();
    }

    fn fsync(
        &self,
        _req: &Request,
        ino: INodeNo,
        fh: FileHandle,
        datasync: bool,
        reply: ReplyEmpty,
    ) {
        let res = self.open_file(fh).and_then(|of| {
            if datasync {
                of.file.sync_data()
            } else {
                of.file.sync_all()
            }
            .map_err(errno)?;
            // M20：首次对刚 `copy_up` 或新建的上层文件 `fsync` 时同步其上层父目录链，防止断电丢目录项。
            if of.on_upper
                && of.needs_dir_sync.swap(false, Ordering::AcqRel)
                && let Ok(rel) = self.rel(ino)
            {
                self.layers.sync_upper_parents(&rel);
            }
            Ok(())
        });
        answer!(reply, res, |()| reply.ok());
    }

    fn fsyncdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        datasync: bool,
        reply: ReplyEmpty,
    ) {
        let res = self.rel(ino).and_then(|rel| {
            let (path, _, on_upper) = self.layers.locate_with_layer(&rel).map_err(errno)?;
            if !on_upper {
                return Ok(());
            }
            let dir = std::fs::File::open(path).map_err(errno)?;
            if datasync {
                dir.sync_data()
            } else {
                dir.sync_all()
            }
            .map_err(errno)
        });
        answer!(reply, res, |()| reply.ok());
    }

    fn opendir(&self, _req: &Request, ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        let res = self.rel(ino).and_then(|rel| {
            let (_, meta) = self.locate(&rel)?;
            let entries = self.list(ino.0, &rel)?;
            self.rec.note(Kind::Listed, &rel);
            let fh = self.next_fh.fetch_add(1, Ordering::Relaxed);
            let mut dirs = self.dirs.lock().unwrap_or_else(|e| e.into_inner());
            dirs.insert(
                fh,
                OpenDir {
                    ino: ino.0,
                    entries: Arc::new(entries),
                    meta,
                },
            );
            Ok(FileHandle(fh))
        });
        answer!(reply, res, |fh| reply.opened(fh, FopenFlags::empty()));
    }

    fn readdir(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let entries = self
            .dirs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&fh.0)
            .map(|d| Arc::clone(&d.entries));
        let Some(entries) = entries else {
            return reply.error(Errno::EBADF);
        };
        for (i, e) in entries.iter().enumerate().skip(offset as usize) {
            if reply.add(INodeNo(e.ino), i as u64 + 1, e.kind, &e.name) {
                break;
            }
        }
        reply.ok();
    }

    fn releasedir(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _f: OpenFlags,
        reply: ReplyEmpty,
    ) {
        self.dirs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&fh.0);
        reply.ok();
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        answer!(reply, self.statfs_of(), |s| reply.statfs(
            s.f_blocks,
            s.f_bfree,
            s.f_bavail,
            s.f_files,
            s.f_ffree,
            s.f_bsize as u32,
            s.f_namemax as u32,
            s.f_frsize as u32,
        ));
    }

    fn create(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        flags: i32,
        _kill_suid_gid: bool,
        _owner: fuser::Owner,
        reply: ReplyCreate,
    ) {
        let res = (|| {
            let rel = self.child(parent, name)?;
            let excl = flags & libc::O_EXCL != 0;
            let writes = Self::writes(flags);
            let trunc = flags & libc::O_TRUNC != 0;
            let writable = OpenFlags(flags).acc_mode() != OpenAccMode::O_RDONLY;
            let (attr, fh, existed) = self.layers.create_with(
                &rel,
                excl,
                writes,
                trunc,
                errno,
                |real, existed, on_upper, copied| {
                    let file = self.open_with(real, flags, Some(mode))?;
                    if !existed {
                        let perm = std::fs::Permissions::from_mode(mode & !umask & 0o7777);
                        file.set_permissions(perm).map_err(errno)?;
                    }
                    let ino = self.nodes.lookup(&rel);
                    let attr = Self::attr(ino, &file.metadata().map_err(errno)?)?;
                    let fh = self.keep_file(INodeNo(ino), file, on_upper, writable, copied);
                    Ok((attr, fh, existed))
                },
            )?;
            self.note_open(&rel, flags);
            if !existed || writes {
                self.rec.note(Kind::Written, &rel);
            }
            Ok((attr, fh))
        })();
        answer!(reply, res, |(attr, fh)| reply.created(
            &self.ttl,
            &attr,
            Generation(0),
            fh,
            self.keep_cache()
        ));
    }

    fn fallocate(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        length: u64,
        mode: i32,
        reply: ReplyEmpty,
    ) {
        let res = self.file(fh).and_then(|f| {
            // SAFETY: fd 在 `f` 活着时一直有效。
            check_rc(unsafe {
                libc::fallocate(
                    f.as_raw_fd(),
                    mode,
                    offset as libc::off_t,
                    length as libc::off_t,
                )
            })
        });
        answer!(reply, res, |()| reply.ok());
    }
}
