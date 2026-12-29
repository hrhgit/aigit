//! 只读发现用户本地独立插件包。

use crate::{Result, err};
use aigit_plugin_kit::platform;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// 用户本地独立包当前选择的可执行文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPlugin {
    pub id: String,
    pub release: PackageVersion,
    pub path: PathBuf,
    pub executable: PathBuf,
    pub command_only: bool,
    interfaces: BTreeMap<String, i64>,
}

impl InstalledPlugin {
    pub fn bin_dir(&self) -> Option<&Path> {
        self.executable.parent()
    }

    pub fn check_interfaces(&self) -> Result<()> {
        for (name, supported) in [
            ("kernel_request", aigit_plugin_kit::center::PROTOCOL),
            (
                "host_wire",
                i64::from(aigit_host_kit::contract::CONTRACT_VERSION),
            ),
        ] {
            if let Some(required) = self.interfaces.get(name)
                && *required != supported
            {
                return err(
                    "plugin_interface",
                    format!(
                        "独立插件 {} {} 要求 {name}={required}，当前 setup 支持 {supported}",
                        self.id, self.release.version
                    ),
                );
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageVersion {
    pub version: String,
    pub commit: Option<String>,
}

#[derive(Debug, Deserialize)]
struct InstalledState {
    schema: u32,
    history: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct InstalledManifest {
    schema: u32,
    id: String,
    version: String,
    entrypoints: Vec<InstalledEntrypoint>,
    #[serde(default)]
    build: InstalledBuild,
    #[serde(default)]
    interfaces: BTreeMap<String, i64>,
    capabilities: Option<InstalledCapabilities>,
}

#[derive(Debug, Default, Deserialize)]
struct InstalledBuild {
    cargo_version: Option<String>,
    commit: Option<String>,
}

#[derive(Debug, Deserialize)]
struct InstalledCapabilities {
    points: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct InstalledEntrypoint {
    name: String,
    path: PathBuf,
}

/// 按 `aigit plugins` 的规则解析安装根目录。
pub fn install_root(base: Option<&Path>) -> Option<PathBuf> {
    let root = std::env::var_os("AIGIT_INSTALL_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| platform::home_dir().map(|home| home.join(".local/aigit")))?;
    if root.is_absolute() {
        Some(root)
    } else {
        let base = base
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())?;
        Some(base.join(root))
    }
}

/// 读取用户本地目录里当前有效的独立包选择。
/// 没有 current 记录的目录可能是中断安装留下的临时目录，直接跳过。已有 current 记录但状态或入口无效时返回错误。
pub fn installed_plugins() -> Result<Vec<InstalledPlugin>> {
    installed_plugins_at(None)
}

pub fn installed_plugin(id: &str) -> Result<Option<InstalledPlugin>> {
    installed_plugin_at(id, install_root(None).as_deref())
}

pub(crate) fn installed_plugin_at(
    id: &str,
    root: Option<&Path>,
) -> Result<Option<InstalledPlugin>> {
    let Some(root) = root else {
        return Ok(None);
    };
    if !valid_plugin_id(id) {
        return Ok(None);
    }
    let dir = root.join("plugins").join(id);
    match fs::symlink_metadata(&dir) {
        Ok(metadata) if metadata.is_dir() => read_installed(root, id, &dir),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn installed_plugins_at(base: Option<&Path>) -> Result<Vec<InstalledPlugin>> {
    let Some(root) = install_root(base) else {
        return Ok(Vec::new());
    };
    let plugins_dir = root.join("plugins");
    let entries = match fs::read_dir(&plugins_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if !valid_plugin_id(&id) || !entry.file_type()?.is_dir() {
            continue;
        }
        if let Some(plugin) = read_installed(&root, &id, &entry.path())? {
            found.push(plugin);
        }
    }
    found.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(found)
}

fn read_installed(root: &Path, id: &str, dir: &Path) -> Result<Option<InstalledPlugin>> {
    let current = dir.join("current.json");
    if !current.is_file() {
        return Ok(None);
    }
    let state: InstalledState = read_json(&current, "state")?;
    if state.schema != 1 {
        return err(
            "state",
            format!("{} 的安装记录格式不受支持", current.display()),
        );
    }
    let Some(version) = state.history.last() else {
        return Ok(None);
    };
    let version_path = Path::new(version);
    if !version_path
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
        || version_path.components().count() != 1
    {
        return err("state", format!("{} 的版本目录名无效", current.display()));
    }
    let path = dir.join(version);
    if !fs::symlink_metadata(&path)
        .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
    {
        return err("state", format!("独立插件版本目录无效：{}", path.display()));
    }
    let manifest_path = path.join("plugin.json");
    let manifest: InstalledManifest = read_json(&manifest_path, "manifest")?;
    if manifest.schema != 2 || manifest.id != id || manifest.version != *version {
        return err(
            "manifest",
            format!(
                "清单 {} 的 schema 或插件名无效（需要 schema 2）",
                manifest_path.display()
            ),
        );
    }
    let expected_name = format!("aigit-{id}");
    let expected_path =
        Path::new("bin").join(format!("{}{}", expected_name, std::env::consts::EXE_SUFFIX));
    let Some(entrypoint) = manifest
        .entrypoints
        .iter()
        .find(|entry| entry.name == expected_name && entry.path == expected_path)
    else {
        return err(
            "manifest",
            format!(
                "清单 {} 缺少主入口 {expected_name}",
                manifest_path.display()
            ),
        );
    };
    let version_executable = path.join(&entrypoint.path);
    if !version_executable.is_file() {
        return err(
            "manifest",
            format!("独立插件入口不存在：{}", version_executable.display()),
        );
    }
    let stable = root
        .join("bin")
        .join(format!("aigit-{id}{}", std::env::consts::EXE_SUFFIX));
    let executable = if stable.is_file() {
        stable
    } else {
        version_executable
    };
    Ok(Some(InstalledPlugin {
        id: id.to_string(),
        release: PackageVersion {
            version: manifest.build.cargo_version.unwrap_or(manifest.version),
            commit: manifest.build.commit,
        },
        path,
        executable,
        command_only: manifest
            .capabilities
            .is_some_and(|caps| caps.points.is_empty()),
        interfaces: manifest.interfaces,
    }))
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path, kind: &'static str) -> Result<T> {
    serde_json::from_slice(
        &fs::read(path)
            .map_err(|e| crate::Error::new(kind, format!("读取 {} 失败：{e}", path.display())))?,
    )
    .map_err(|e| crate::Error::new(kind, format!("{} 无效：{e}", path.display())))
}

fn valid_plugin_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}
