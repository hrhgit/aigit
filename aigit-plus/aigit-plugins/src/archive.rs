//! Read the two archive formats produced by release/package.sh.

use aigit_plugin_kit::{Error, Result, err, platform};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek};
use std::path::{Component, Path, PathBuf};

pub fn open_verified(path: &Path) -> Result<(File, String)> {
    let mut checksum = OsString::from(path.as_os_str());
    checksum.push(".sha256");
    let expected = fs::read_to_string(&checksum).map_err(|e| {
        Error::new(
            "checksum",
            format!("读取校验文件 {} 失败：{e}", Path::new(&checksum).display()),
        )
    })?;
    let expected = expected.split_whitespace().next().unwrap_or("");
    let mut file = File::open(path)?;
    let actual = digest(&mut file)?;
    if !actual.eq_ignore_ascii_case(expected) {
        return err(
            "checksum",
            format!("{} 的 SHA256 与校验文件不符", path.display()),
        );
    }
    file.rewind()?;
    Ok((file, actual))
}

pub fn digest(input: &mut impl Read) -> io::Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(&mut hex, "{byte:02x}").expect("writing to String cannot fail");
    }
    Ok(hex)
}

pub fn unpack(file: File, name: &Path, stage: &Path) -> Result<PathBuf> {
    if name.extension().is_some_and(|ext| ext == "zip") {
        let mut zip = zip::ZipArchive::new(file).map_err(zip_error)?;
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index).map_err(zip_error)?;
            // Check the original ZIP name, which uses '/' on every target.
            let path = PathBuf::from(entry.name());
            if entry.is_dir() {
                fs::create_dir_all(destination(stage, &path)?)?;
            } else if entry.is_file() {
                unpack_file(stage, &path, &mut entry)?;
            } else {
                return err("archive", format!("不支持的 ZIP 条目：{}", path.display()));
            }
        }
    } else if name.as_os_str().to_string_lossy().ends_with(".tar.gz") {
        let mut tar = tar::Archive::new(GzDecoder::new(file));
        for entry in tar.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            let kind = entry.header().entry_type();
            if kind.is_dir() {
                fs::create_dir_all(destination(stage, &path)?)?;
            } else if kind.is_file() {
                let executable = entry.header().mode()? & 0o111 != 0;
                let path = unpack_file(stage, &path, &mut entry)?;
                if executable {
                    platform::set_executable(&path)?;
                }
            } else {
                return err("archive", format!("不支持的 tar 条目：{}", path.display()));
            }
        }
    } else {
        return err("archive", "插件包须为 .tar.gz 或 .zip");
    }
    let mut entries = fs::read_dir(stage)?;
    let only = entries.next().transpose()?.map(|entry| entry.path());
    if let Some(dir) = only.filter(|path| path.is_dir())
        && entries.next().is_none()
    {
        return Ok(dir);
    }
    err("archive", "插件包须有唯一的顶层目录")
}

fn destination(stage: &Path, member: &Path) -> Result<PathBuf> {
    if member.as_os_str().is_empty()
        || member.to_string_lossy().contains(['\\', ':', '\0'])
        || !member
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return err("archive", format!("不合法的归档路径：{}", member.display()));
    }
    Ok(stage.join(member))
}

fn unpack_file(stage: &Path, member: &Path, input: &mut impl Read) -> Result<PathBuf> {
    let path = destination(stage, member)?;
    fs::create_dir_all(path.parent().expect("validated relative path"))?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    io::copy(input, &mut file)?;
    Ok(path)
}

fn zip_error(error: zip::result::ZipError) -> Error {
    Error::new("archive", error.to_string())
}
