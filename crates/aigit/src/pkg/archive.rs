//! 统一来源加载与安全解包：支持本地目录、`.tar.gz` 与 `.zip`（大包与单插件包共用）。

use super::manifest::{PluginManifest, ReleaseManifest, hex_lower, tree_sha256};
use aigit_core::error::{Error, Result, err};
use aigit_core::platform;
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek};
use std::path::{Component, Path, PathBuf};
use tempfile::TempDir;

/// 解包或定位后的统一来源：大包（含 `release.json`）或单插件包（含 `plugin.json`）。
pub enum LoadedSource {
    Bundle {
        _stage: Option<TempDir>,
        release: ReleaseManifest,
        units: BTreeMap<String, StagedUnit>,
    },
    Single {
        _stage: Option<TempDir>,
        unit: StagedUnit,
    },
}

pub struct StagedUnit {
    pub manifest: PluginManifest,
    pub dir: PathBuf,
    pub sha256: String,
}

impl LoadedSource {
    /// 从本地目录、`.tar.gz` 或 `.zip` 加载；归档文件默认校验相邻 `.sha256`。
    pub fn open(path: &Path) -> Result<Self> {
        let (_stage, root) = if path.is_dir() {
            (None, path.to_path_buf())
        } else if path.is_file() {
            let (file, _) = open_verified(path)?;
            let stage = TempDir::new()?;
            let extracted = unpack(file, path, stage.path())?;
            (Some(stage), extracted)
        } else {
            return err(
                "not_found",
                format!("找不到安装包或目录：{}", path.display()),
            );
        };

        if root.join("release.json").is_file() {
            let release = ReleaseManifest::load(&root)?;
            let mut units = BTreeMap::new();

            let core_dir = safe_subpath(&root, &release.core.path)?;
            let core_sha = tree_sha256(&core_dir)?;
            if !core_sha.eq_ignore_ascii_case(&release.core.sha256) {
                return err("checksum", "发行包中 core 的内容校验和不匹配");
            }
            let core_manifest = PluginManifest::load(&core_dir, Some("core"))?;
            if core_manifest.version != release.core.version {
                return err("manifest", "core/plugin.json 与 release.json 版本不一致");
            }
            units.insert(
                "core".into(),
                StagedUnit {
                    manifest: core_manifest,
                    dir: core_dir,
                    sha256: core_sha,
                },
            );

            for (id, entry) in &release.plugins {
                let pdir = safe_subpath(&root, &entry.path)?;
                let sha = tree_sha256(&pdir)?;
                if !sha.eq_ignore_ascii_case(&entry.sha256) {
                    return err("checksum", format!("发行包中插件 {id} 的内容校验和不匹配"));
                }
                let manifest = PluginManifest::load(&pdir, Some(id))?;
                if manifest.version != entry.version
                    || manifest.requires != entry.requires
                    || manifest.daemon != entry.daemon
                {
                    return err(
                        "manifest",
                        format!(
                            "插件 {id} 的 plugin.json 与 release.json 版本、依赖或常驻声明不一致"
                        ),
                    );
                }
                units.insert(
                    id.clone(),
                    StagedUnit {
                        manifest,
                        dir: pdir,
                        sha256: sha,
                    },
                );
            }
            return Ok(Self::Bundle {
                _stage,
                release,
                units,
            });
        }

        if root.join("plugin.json").is_file() {
            let manifest = PluginManifest::load(&root, None)?;
            let sha256 = tree_sha256(&root)?;
            return Ok(Self::Single {
                _stage,
                unit: StagedUnit {
                    manifest,
                    dir: root,
                    sha256,
                },
            });
        }

        err(
            "manifest",
            format!(
                "{} 中既没有 release.json 也没有 plugin.json",
                path.display()
            ),
        )
    }
}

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
    Ok(hex_lower(&hash.finalize()))
}

fn unpack(file: File, name: &Path, stage: &Path) -> Result<PathBuf> {
    if name.extension().is_some_and(|ext| ext == "zip") {
        let mut zip =
            zip::ZipArchive::new(file).map_err(|e| Error::new("archive", e.to_string()))?;
        for index in 0..zip.len() {
            let mut entry = zip
                .by_index(index)
                .map_err(|e| Error::new("archive", e.to_string()))?;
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
                let dest = unpack_file(stage, &path, &mut entry)?;
                if executable {
                    platform::make_executable(&dest)?;
                }
            } else if kind.is_hard_link() {
                let target = entry
                    .link_name()?
                    .ok_or_else(|| Error::new("archive", "硬链接条目缺少目标"))?;
                let src = destination(stage, target.as_ref())?;
                let dst = destination(stage, &path)?;
                fs::create_dir_all(dst.parent().expect("validated relative path"))?;
                if fs::hard_link(&src, &dst).is_err() {
                    fs::copy(&src, &dst)?;
                }
            } else {
                return err("archive", format!("不支持的 tar 条目：{}", path.display()));
            }
        }
    } else {
        return err("archive", "安装包须为 .tar.gz、.zip 或已解压目录");
    }
    let mut entries = fs::read_dir(stage)?;
    let only = entries.next().transpose()?.map(|entry| entry.path());
    if let Some(dir) = only.filter(|path| path.is_dir())
        && entries.next().is_none()
    {
        return Ok(dir);
    }
    err("archive", "安装包须有唯一的顶层目录")
}

fn safe_subpath(root: &Path, rel: &str) -> Result<PathBuf> {
    let trimmed = rel.trim_end_matches('/');
    let p = destination(root, Path::new(trimmed))?;
    if !p.is_dir() {
        return err("manifest", format!("安装包缺少目录 {rel}"));
    }
    Ok(p)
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
