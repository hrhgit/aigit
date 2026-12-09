//! 行式路径记录文件的共用转义与落盘工具（供 `whiteouts.rs` 与 `layers/swap.rs` 共用，C10）。

use crate::imp;
use aigit_plugin_kit::fsutil;
use std::io::{ErrorKind, Result, Write};
use std::path::{Path, PathBuf};

/// 把原始路径字节转义成单行安全字节：`\` → `\\`，`\n` → `\n`。
pub(crate) fn escape(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'\\' => out.extend(b"\\\\"),
            b'\n' => out.extend(b"\\n"),
            _ => out.push(b),
        }
    }
    out
}

/// [`escape`] 的逆变换。
pub(crate) fn unescape(line: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(line.len());
    let mut it = line.iter();
    while let Some(&b) = it.next() {
        match (b, it.as_slice().first()) {
            (b'\\', Some(b'n')) => {
                out.push(b'\n');
                it.next();
            }
            (b'\\', Some(b'\\')) => {
                out.push(b'\\');
                it.next();
            }
            _ => out.push(b),
        }
    }
    out
}

/// 写一份私有临时文件并 `sync_all`，失败自动删临时文件；供两阶段提交使用。
pub(crate) fn write_temp_synced(target: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let tmp = fsutil::temp_path(target);
    let mut f = aigit_plugin_kit::platform::create_private_file(&tmp)?;
    let res = f.write_all(bytes).and_then(|()| f.sync_all());
    drop(f);
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(tmp)
}

/// 把单个路径原子写成单行记录文件（如 `<layer>/lower`），同时落盘文件和父目录。
pub(crate) fn write_path_file(record: &Path, target: &Path) -> Result<()> {
    let mut bytes = imp::path_bytes(target);
    bytes.push(b'\n');
    fsutil::write_private_atomic(record, &bytes, true, true)
}

/// 写单个路径的临时记录文件并 `sync_all`（未改名生效）。
pub(crate) fn write_path_file_temp(record: &Path, target: &Path) -> Result<PathBuf> {
    let mut bytes = imp::path_bytes(target);
    bytes.push(b'\n');
    write_temp_synced(record, &bytes)
}

/// 读由 [`write_path_file`] 写下的单行路径文件；不存在或为空时返回 `Ok(None)`。
pub(crate) fn read_path_file(path: &Path) -> Result<Option<PathBuf>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let line = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
            Ok((!line.is_empty()).then(|| imp::path_from_bytes(line)))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_unescape_round_trip() {
        let raw = b"a\\b\nc\\n".to_vec();
        let enc = escape(&raw);
        assert!(!enc.contains(&b'\n'));
        assert_eq!(unescape(&enc), raw);
    }
}
