//! File mappings may outlive the name on Unix. Windows must release them
//! before the name can be replaced and uses a write-through rename.
use std::{fs, io, path::Path};

pub(crate) const PIN_FILE: bool = cfg!(windows);

pub(crate) fn sync_parent(path: &Path) -> io::Result<()> {
    if PIN_FILE {
        return Ok(());
    }
    fs::File::open(path.parent().unwrap())?.sync_all()
}

#[cfg(not(windows))]
pub(crate) fn replace(temp: &Path, path: &Path) -> io::Result<()> {
    fs::rename(temp, path)
}

#[cfg(windows)]
pub(crate) fn replace(temp: &Path, path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (from, to) = (wide(temp), wide(path));
    const REPLACE_EXISTING: u32 = 1;
    const WRITE_THROUGH: u32 = 8;
    // SAFETY: both terminated names remain alive for the entire call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), REPLACE_EXISTING | WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
