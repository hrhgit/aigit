use aigit_plugin_kit::{Error, Result, err, platform};
use semver::Version;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const TARGET: &str = env!("AIGIT_PLUGIN_TARGET");
pub const ARCHIVE_SUFFIX: &str = if cfg!(windows) { "zip" } else { "tar.gz" };

#[derive(Deserialize)]
pub struct Manifest {
    schema: u32,
    pub id: String,
    pub version: Version,
    build: Build,
    entrypoints: Vec<Entry>,
    #[serde(default)]
    assets: Vec<String>,
    #[serde(default)]
    interfaces: BTreeMap<String, i64>,
}

#[derive(Deserialize)]
struct Build {
    target: String,
}

#[derive(Deserialize)]
struct Entry {
    name: String,
    path: PathBuf,
}

pub fn valid_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

pub fn archive_name(id: &str, version: &Version) -> String {
    format!("aigit-{id}-{version}-{TARGET}.{ARCHIVE_SUFFIX}")
}

pub fn check_id(id: &str) -> Result<()> {
    if valid_id(id) {
        Ok(())
    } else {
        err("usage", format!("无效的插件名 {id:?}"))
    }
}

impl Manifest {
    pub fn load(dir: &Path, id: &str) -> Result<Self> {
        let path = dir.join("plugin.json");
        let manifest: Self =
            serde_json::from_slice(&fs::read(&path).map_err(|e| {
                Error::new("manifest", format!("读取 {} 失败：{e}", path.display()))
            })?)
            .map_err(|e| Error::new("manifest", format!("清单 {} 无效：{e}", path.display())))?;
        if manifest.schema != 1 || manifest.id != id {
            return err("manifest", format!("清单须使用 schema 1，插件名须为 {id}"));
        }
        if manifest.build.target != TARGET {
            return err(
                "target",
                format!("包的目标为 {}，本机需要 {TARGET}", manifest.build.target),
            );
        }
        let mut names = BTreeSet::new();
        for entry in &manifest.entrypoints {
            let name = entry.name.strip_prefix("aigit-").unwrap_or("");
            let expected =
                Path::new("bin").join(format!("{}{}", entry.name, std::env::consts::EXE_SUFFIX));
            if !valid_id(name) || entry.path != expected || !names.insert(entry.name.as_str()) {
                return err(
                    "manifest",
                    format!("入口 {} 的名字或路径不合法", entry.name),
                );
            }
            let path = dir.join(&entry.path);
            if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
                return err("manifest", format!("包内缺少入口 {}", entry.path.display()));
            }
        }
        if !names.contains(format!("aigit-{id}").as_str()) {
            return err("manifest", format!("清单缺少主入口 aigit-{id}"));
        }
        for asset in &manifest.assets {
            if !valid_id(asset) || !fs::symlink_metadata(dir.join(asset)).is_ok_and(|m| m.is_dir())
            {
                return err("manifest", format!("包内资源目录 {asset:?} 缺失或无效"));
            }
        }
        Ok(manifest)
    }

    pub fn check_kernel_interface(&self) -> Result<()> {
        let supported = aigit_plugin_kit::center::PROTOCOL;
        if let Some(required) = self.interfaces.get("kernel_request")
            && *required != supported
        {
            return err(
                "plugin_interface",
                format!(
                    "独立插件 {} {} 要求 kernel_request={required}，当前支持 {supported}",
                    self.id, self.version
                ),
            );
        }
        Ok(())
    }

    pub fn entrypoint_paths(&self) -> impl Iterator<Item = &Path> {
        self.entrypoints.iter().map(|entry| entry.path.as_path())
    }

    pub fn make_executable(&self, dir: &Path) -> Result<()> {
        for path in self.entrypoint_paths() {
            platform::set_executable(&dir.join(path))?;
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
