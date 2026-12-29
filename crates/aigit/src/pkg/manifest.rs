//! 统一插件清单 `plugin.json`（schema 2）、大包总清单 `release.json`（schema 1）、
//! SemVer + `-dev` 开发版约束匹配与确定性目录内容校验。

use aigit_core::error::{Error, Result, err};
use aigit_core::platform;
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const TARGET: &str = env!("AIGIT_BUILD_TARGET");
pub const KERNEL_PROTOCOL: i64 = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PluginManifest {
    pub schema: u32,
    pub id: String,
    pub version: Version,
    pub build: BuildInfo,
    pub entrypoints: Vec<Entry>,
    #[serde(default)]
    pub requires: BTreeMap<String, String>,
    #[serde(default)]
    pub daemon: bool,
    #[serde(default)]
    pub assets: Vec<String>,
    #[serde(default)]
    pub interfaces: BTreeMap<String, i64>,
    #[serde(default)]
    pub capabilities: Capabilities,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildInfo {
    #[serde(default)]
    pub cargo_version: Option<Version>,
    pub target: String,
    #[serde(default)]
    pub commit: String,
    #[serde(default)]
    pub dirty: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Capabilities {
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default)]
    pub points: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub schema: u32,
    pub version: Version,
    pub target: String,
    #[serde(default)]
    pub commit: String,
    #[serde(default)]
    pub dirty: bool,
    pub core: ReleaseCore,
    #[serde(default)]
    pub plugins: BTreeMap<String, ReleasePlugin>,
    #[serde(default)]
    pub sets: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseCore {
    pub version: Version,
    pub path: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleasePlugin {
    pub version: Version,
    #[serde(default)]
    pub requires: BTreeMap<String, String>,
    #[serde(default)]
    pub daemon: bool,
    pub path: String,
    pub sha256: String,
}

pub fn valid_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

pub fn check_id(id: &str) -> Result<()> {
    if valid_id(id) {
        Ok(())
    } else {
        err("usage", format!("无效的插件名 {id:?}"))
    }
}

/// 检查版本 `version` 是否满足 SemVer 范围约束 `req_str`。
///
/// 自用递增开发版（`X.Y.Z-dev.<N>+<sha>`）在不带预发布标签的约束下按基础版本 `X.Y.Z` 比较，
/// 从而 `0.4.1-dev.388` 满足 `^0.4.0` 与 `<0.5.0`，而 `0.5.0-dev.1` 不满足 `^0.4.0`；
/// 约束里显式写出 `-dev` 下限时，按完整 SemVer 精确比较。
pub fn version_matches(version: &Version, req_str: &str) -> Result<bool> {
    let req = VersionReq::parse(req_str.trim())
        .map_err(|e| Error::new("manifest", format!("无效的版本约束 {req_str:?}：{e}")))?;
    if req.matches(version) {
        return Ok(true);
    }
    let has_pre_comparator = req.comparators.iter().any(|c| !c.pre.is_empty());
    if !has_pre_comparator && version.pre.as_str().starts_with("dev.") {
        let base = Version::new(version.major, version.minor, version.patch);
        return Ok(req.matches(&base));
    }
    Ok(false)
}

impl PluginManifest {
    /// 读取并完整校验 `dir/plugin.json`（`schema: 2`）。`expected_id` 为 `Some` 时强校验一致。
    pub fn load(dir: &Path, expected_id: Option<&str>) -> Result<Self> {
        let path = dir.join("plugin.json");
        let bytes = fs::read(&path)
            .map_err(|e| Error::new("manifest", format!("读取 {} 失败：{e}", path.display())))?;
        let manifest: Self = serde_json::from_slice(&bytes)
            .map_err(|e| Error::new("manifest", format!("清单 {} 无效：{e}", path.display())))?;
        if manifest.schema != 2 {
            return err(
                "manifest",
                format!("不支持的插件清单 schema {}（需要 2）", manifest.schema),
            );
        }
        check_id(&manifest.id)?;
        if let Some(id) = expected_id
            && manifest.id != id
        {
            return err(
                "manifest",
                format!("清单插件名为 {}，预期为 {id}", manifest.id),
            );
        }
        if manifest.build.target != TARGET {
            return err(
                "target",
                format!("包的目标为 {}，本机需要 {TARGET}", manifest.build.target),
            );
        }
        for (dep, req) in &manifest.requires {
            check_id(dep)?;
            if dep == &manifest.id {
                return err("manifest", format!("插件 {} 不能依赖自身", manifest.id));
            }
            VersionReq::parse(req.trim()).map_err(|e| {
                Error::new(
                    "manifest",
                    format!(
                        "插件 {} 的依赖 {dep} 版本约束 {req:?} 无效：{e}",
                        manifest.id
                    ),
                )
            })?;
        }
        let mut names = BTreeSet::new();
        for entry in &manifest.entrypoints {
            let expected =
                Path::new("bin").join(format!("{}{}", entry.name, std::env::consts::EXE_SUFFIX));
            let valid_name = if manifest.id == "core" {
                entry.name == "aigit"
            } else {
                entry.name.strip_prefix("aigit-").is_some_and(valid_id)
            };
            if !valid_name || entry.path != expected || !names.insert(entry.name.as_str()) {
                return err(
                    "manifest",
                    format!("入口 {} 的名字或路径不合法", entry.name),
                );
            }
            let file = dir.join(&entry.path);
            if !fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file()) {
                return err("manifest", format!("包内缺少入口 {}", entry.path.display()));
            }
        }
        let main_bin = if manifest.id == "core" {
            "aigit".to_string()
        } else {
            format!("aigit-{}", manifest.id)
        };
        if !names.contains(main_bin.as_str()) {
            return err("manifest", format!("清单缺少主入口 {main_bin}"));
        }
        for asset in &manifest.assets {
            if !valid_id(asset) || !fs::symlink_metadata(dir.join(asset)).is_ok_and(|m| m.is_dir())
            {
                return err("manifest", format!("包内资源目录 {asset:?} 缺失或无效"));
            }
        }
        manifest.check_kernel_interface()?;
        Ok(manifest)
    }

    pub fn check_kernel_interface(&self) -> Result<()> {
        if let Some(&required) = self.interfaces.get("kernel_request")
            && required != KERNEL_PROTOCOL
        {
            return err(
                "plugin_interface",
                format!(
                    "插件 {} {} 要求 kernel_request={required}，当前支持 {KERNEL_PROTOCOL}",
                    self.id, self.version
                ),
            );
        }
        Ok(())
    }

    pub fn make_executable(&self, dir: &Path) -> Result<()> {
        for entry in &self.entrypoints {
            platform::make_executable(&dir.join(&entry.path))?;
        }
        Ok(())
    }

    pub fn executable(&self, dir: &Path, name: &str) -> Result<PathBuf> {
        self.entrypoints
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| dir.join(&entry.path))
            .ok_or_else(|| Error::new("entrypoint", format!("插件 {} 未声明程序 {name}", self.id)))
    }
}

impl ReleaseManifest {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("release.json");
        let bytes = fs::read(&path)
            .map_err(|e| Error::new("manifest", format!("读取 {} 失败：{e}", path.display())))?;
        let manifest: Self = serde_json::from_slice(&bytes).map_err(|e| {
            Error::new("manifest", format!("发行清单 {} 无效：{e}", path.display()))
        })?;
        if manifest.schema != 1 {
            return err(
                "manifest",
                format!("不支持的发行清单 schema {}（需要 1）", manifest.schema),
            );
        }
        if manifest.target != TARGET {
            return err(
                "target",
                format!("安装包目标为 {}，本机需要 {TARGET}", manifest.target),
            );
        }
        for (id, entry) in &manifest.plugins {
            check_id(id)?;
            if id == "core" {
                return err("manifest", "plugins 不能重复声明 core");
            }
            for (dep, req) in &entry.requires {
                check_id(dep)?;
                VersionReq::parse(req.trim()).map_err(|e| {
                    Error::new(
                        "manifest",
                        format!("发行清单插件 {id} 的依赖 {dep} 约束 {req:?} 无效：{e}"),
                    )
                })?;
            }
        }
        Ok(manifest)
    }
}

/// 确定性计算目录下全部常规文件的 SHA256（与 `release/bundle_manifest.py` 算法一致）。
pub fn tree_sha256(root: &Path) -> io::Result<String> {
    let mut files = Vec::new();
    collect_files(root, root, &mut files)?;
    files.sort();
    let mut hash = Sha256::new();
    for rel in files {
        hash.update(rel.as_bytes());
        hash.update([0u8]);
        hash.update(fs::read(root.join(&rel))?);
        hash.update([0u8]);
    }
    Ok(hex_lower(&hash.finalize()))
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_files(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(io::Error::other)?
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push(rel);
        }
    }
    Ok(())
}

pub fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_version_matches_caret_without_crossing_minor() {
        let dev41 = Version::parse("0.4.1-dev.388+ea0b6683").unwrap();
        let dev50 = Version::parse("0.5.0-dev.1+12345678").unwrap();
        assert!(version_matches(&dev41, "^0.4.0").unwrap());
        assert!(version_matches(&dev41, ">=0.4.0, <0.5.0").unwrap());
        assert!(!version_matches(&dev50, "^0.4.0").unwrap());
        assert!(version_matches(&dev41, ">=0.4.1-dev.300, <0.5.0").unwrap());
        assert!(!version_matches(&dev41, ">=0.4.1-dev.400, <0.5.0").unwrap());
    }

    #[test]
    fn kernel_protocol_constant_matches_core() {
        assert_eq!(KERNEL_PROTOCOL, aigit_core::request::PROTOCOL);
    }
}
