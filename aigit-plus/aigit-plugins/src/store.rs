use crate::archive;
use crate::manifest::{self, Manifest};
use aigit_plugin_kit::{Error, Result, err, fsutil, platform};
use semver::Version;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const CURRENT: &str = "current.json";
const RECEIPT: &str = ".aigit-package.json";
type Inventory = BTreeMap<PathBuf, Option<String>>;

#[derive(Deserialize, Serialize)]
struct State {
    schema: u32,
    // The last entry is active. Popping it restores the prior selection.
    history: Vec<Version>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            schema: 1,
            history: Vec::new(),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    archive_sha256: String,
    files: Inventory,
}

#[derive(Serialize)]
pub struct Installed {
    pub id: String,
    pub version: Version,
    pub path: PathBuf,
}

#[derive(Serialize)]
pub struct Change {
    pub changed: bool,
    pub plugin: Option<Installed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registration: Option<RegistrationRefresh>,
}

#[derive(Serialize)]
pub struct RegistrationRefresh {
    pub changed: bool,
    pub path: PathBuf,
}

impl Change {
    pub fn text(&self) -> String {
        match &self.plugin {
            Some(plugin) => format!(
                "{} {} {}（{}）",
                plugin.id,
                plugin.version,
                if self.changed {
                    "已启用"
                } else {
                    "已是当前版本"
                },
                plugin.path.display()
            ),
            None if self.changed => "已卸载独立插件包".into(),
            None => "没有需要卸载的独立插件包".into(),
        }
    }
}

pub struct Store {
    root: PathBuf,
    launcher_source: Option<PathBuf>,
}

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            launcher_source: None,
        }
    }

    pub fn with_launcher_source(mut self, source: Option<PathBuf>) -> Self {
        self.launcher_source = source;
        self
    }

    pub fn list(&self) -> Result<Vec<Installed>> {
        let Some(entries) = entries(&self.root)? else {
            return Ok(Vec::new());
        };
        let mut found = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().filter(|id| manifest::valid_id(id)) else {
                continue;
            };
            if entry.file_type()?.is_dir()
                && let Some(version) = load_state(&entry.path())?.history.last()
            {
                found.push(installed(id, &entry.path(), version));
            }
        }
        found.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(found)
    }

    pub fn install(
        &self,
        id: &str,
        from: Option<&Path>,
        version: Option<&Version>,
        release_dir: Option<&Path>,
        update: bool,
    ) -> Result<Change> {
        manifest::check_id(id)?;
        let _lock = self.lock()?;
        let dir = self.root.join(id);
        let mut state = load_state(&dir)?;
        if update && state.history.is_empty() {
            return err("not_installed", format!("请先安装独立插件 {id}"));
        }
        let picked = match (from, version) {
            (None, Some(version)) if dir.join(version.to_string()).exists() => version.clone(),
            _ => {
                let (archive, expected_version) = match from {
                    Some(path) => (path.to_path_buf(), version.cloned()),
                    None => {
                        let (path, version) = local_release(release_dir, id, version)?;
                        (path, Some(version))
                    }
                };
                let prepared = archive::open_verified(&archive)?;
                let stage = tempfile::Builder::new()
                    .prefix(".stage-")
                    .tempdir_in(&self.root)?;
                let (file, archive_sha256) = prepared;
                let content = archive::unpack(file, &archive, stage.path())?;
                let manifest = Manifest::load(&content, id)?;
                manifest.check_kernel_interface()?;
                let picked = manifest.version.clone();
                if expected_version.is_some_and(|requested| requested != picked) {
                    return err("version", format!("包的版本为 {picked}，与所选版本不符"));
                }
                check_update(&state, &picked, update)?;
                let dest = dir.join(picked.to_string());
                if real_dir_exists(&dest)? {
                    let receipt: Receipt = read_json(&dest.join(RECEIPT))?;
                    if receipt.archive_sha256 != archive_sha256 {
                        return err("version", format!("{id} {picked} 已存在且包摘要不同"));
                    }
                } else {
                    manifest.make_executable(&content)?;
                    let receipt = Receipt {
                        archive_sha256,
                        files: inventory(&content)?,
                    };
                    let mut file = OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(content.join(RECEIPT))?;
                    file.write_all(&serde_json::to_vec(&receipt)?)?;
                    file.sync_all()?;
                    drop(file);
                    fs::create_dir_all(&dir)?;
                    fs::rename(content, dest)?;
                }
                picked
            }
        };
        check_update(&state, &picked, update)?;
        let manifest = check_version(&dir, id, &picked)?;
        manifest.check_kernel_interface()?;
        self.ensure_launchers(&dir, &manifest)?;
        let changed = state.history.last() != Some(&picked);
        if changed {
            state.history.push(picked.clone());
            save_state(&dir, &state)?;
        }
        Ok(Change {
            changed,
            plugin: Some(installed(id, &dir, &picked)),
            registration: None,
        })
    }

    pub fn rollback(&self, id: &str) -> Result<Change> {
        manifest::check_id(id)?;
        let _lock = self.lock()?;
        let dir = self.root.join(id);
        let mut state = load_state(&dir)?;
        state.history.pop();
        let Some(version) = state.history.last() else {
            return err("no_previous", format!("插件 {id} 没有可回退的版本"));
        };
        let manifest = check_version(&dir, id, version)?;
        manifest.check_kernel_interface()?;
        self.ensure_launchers(&dir, &manifest)?;
        save_state(&dir, &state)?;
        Ok(Change {
            changed: true,
            plugin: Some(installed(id, &dir, version)),
            registration: None,
        })
    }

    pub fn remove(&self, id: &str) -> Result<Change> {
        manifest::check_id(id)?;
        let _lock = self.lock()?;
        let dir = self.root.join(id);
        let state = load_state(&dir)?;
        let mut versions = Vec::new();
        if let Some(entries) = entries(&dir)? {
            for entry in entries {
                let entry = entry?;
                let path = entry.path();
                let version = entry
                    .file_name()
                    .to_str()
                    .and_then(|name| Version::parse(name).ok());
                if let Some(version) = version
                    && real_dir_exists(&path)?
                    && path.join(RECEIPT).is_file()
                {
                    check_version(&dir, id, &version)?;
                    let expected: Receipt = read_json(&path.join(RECEIPT))?;
                    if inventory(&path)? != expected.files {
                        return err(
                            "modified",
                            format!("{} 含修改或额外文件，已保留", path.display()),
                        );
                    }
                    versions.push(path);
                }
            }
        }
        let active = !state.history.is_empty();
        let has_record = dir.join(CURRENT).is_file();
        if !has_record && versions.is_empty() {
            return Ok(Change {
                changed: false,
                plugin: None,
                registration: None,
            });
        }
        if active {
            save_state(&dir, &State::default())?;
        }
        if !versions.is_empty() {
            let removed = tempfile::Builder::new()
                .prefix(".removed-")
                .tempdir_in(&self.root)?;
            for path in &versions {
                let target = removed
                    .path()
                    .join(path.file_name().expect("version directory name"));
                fs::rename(path, target)?;
            }
            let cleanup = removed.path().to_path_buf();
            removed.close().map_err(|e| {
                Error::new(
                    "remove",
                    format!("卸载已生效，清理 {} 失败：{e}", cleanup.display()),
                )
            })?;
        }
        if has_record {
            fs::remove_file(dir.join(CURRENT))?;
        }
        let stable = dir.join("current");
        if stable.exists() {
            fs::remove_dir_all(&stable)?;
        }
        match fs::remove_dir(&dir) {
            Ok(()) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(e) => return Err(e.into()),
        }
        Ok(Change {
            changed: active || !versions.is_empty(),
            plugin: None,
            registration: None,
        })
    }

    pub fn executable(&self, id: &str, bin: Option<&str>) -> Result<PathBuf> {
        manifest::check_id(id)?;
        let dir = self.root.join(id);
        let state = load_state(&dir)?;
        let Some(version) = state.history.last() else {
            return err("not_installed", format!("没有独立安装的插件 {id}"));
        };
        let path = dir.join(version.to_string());
        let manifest = check_version(&dir, id, version)?;
        manifest.executable(&path, bin.unwrap_or(&format!("aigit-{id}")))
    }

    pub fn stable_executable(&self, id: &str) -> Result<PathBuf> {
        manifest::check_id(id)?;
        let path = self
            .root
            .join(id)
            .join("current/bin")
            .join(format!("aigit-{id}{}", std::env::consts::EXE_SUFFIX));
        if !path.is_file() {
            return err("launcher", format!("找不到独立插件 {id} 的稳定入口"));
        }
        path.canonicalize().map_err(Into::into)
    }

    pub fn plugin_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    fn lock(&self) -> Result<fsutil::FileLock> {
        fs::create_dir_all(&self.root)?;
        real_dir_exists(&self.root)?;
        Ok(fsutil::lock_exclusive_checked(&self.root.join(".lock"))?)
    }

    fn ensure_launchers(&self, dir: &Path, manifest: &Manifest) -> Result<()> {
        let Some(source) = &self.launcher_source else {
            return Ok(());
        };
        let source = source
            .canonicalize()
            .map_err(|e| Error::new("launcher", format!("读取 aigit-plugins 入口失败：{e}")))?;
        if !source.is_file() {
            return err(
                "launcher",
                format!("aigit-plugins 入口不存在：{}", source.display()),
            );
        }
        let current = dir.join("current");
        let bin = current.join("bin");
        fs::create_dir_all(&bin)?;
        let temp = bin.join(format!(".aigit-plugins-launcher.{}", std::process::id()));
        let source_id = platform::file_identity(&source);
        for path in manifest.entrypoint_paths() {
            let target = current.join(path);
            if source_id.is_some() && platform::file_identity(&target) == source_id {
                continue;
            }
            let _ = fs::remove_file(&temp);
            if fs::hard_link(&source, &temp).is_err() {
                fs::copy(&source, &temp)?;
            }
            fs::rename(&temp, &target)?;
        }
        Ok(())
    }
}

fn entries(path: &Path) -> Result<Option<fs::ReadDir>> {
    if real_dir_exists(path)? {
        Ok(Some(fs::read_dir(path)?))
    } else {
        Ok(None)
    }
}

fn real_dir_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => Ok(true),
        Ok(_) => err("install_dir", format!("{} 不是普通目录", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn load_state(dir: &Path) -> Result<State> {
    if !real_dir_exists(dir)? {
        return Ok(State::default());
    }
    match fs::read(dir.join(CURRENT)) {
        Ok(bytes) => {
            let state: State = serde_json::from_slice(&bytes).map_err(|e| {
                Error::new("state", format!("{} 的安装记录无效：{e}", dir.display()))
            })?;
            if state.schema != 1 {
                return err("state", format!("{} 的安装记录格式不受支持", dir.display()));
            }
            Ok(state)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(e.into()),
    }
}

fn save_state(dir: &Path, state: &State) -> Result<()> {
    fsutil::write_atomic(&dir.join(CURRENT), &serde_json::to_vec(state)?, true, true)?;
    Ok(())
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&fs::read(path)?)
        .map_err(|e| Error::new("state", format!("{} 无效：{e}", path.display())))
}

fn installed(id: &str, dir: &Path, version: &Version) -> Installed {
    Installed {
        id: id.into(),
        version: version.clone(),
        path: dir.join(version.to_string()),
    }
}

fn check_update(state: &State, picked: &Version, update: bool) -> Result<()> {
    if update && state.history.last().is_some_and(|current| picked < current) {
        return err(
            "version",
            "所选版本早于当前版本，请使用 rollback 或 install --version",
        );
    }
    Ok(())
}

fn check_version(dir: &Path, id: &str, version: &Version) -> Result<Manifest> {
    let path = dir.join(version.to_string());
    if !real_dir_exists(&path)?
        || !fs::symlink_metadata(path.join(RECEIPT)).is_ok_and(|m| m.is_file())
    {
        return err("state", format!("找不到已安装的 {id} {version}"));
    }
    let manifest = Manifest::load(&path, id)?;
    if manifest.version != *version {
        return err("state", format!("{id} 的清单版本与安装目录 {version} 不符"));
    }
    Ok(manifest)
}

fn local_release(
    release_dir: Option<&Path>,
    id: &str,
    version: Option<&Version>,
) -> Result<(PathBuf, Version)> {
    let Some(root) = release_dir.map(|path| path.join(id)) else {
        return err("release", "请设置 AIGIT_RELEASE_DIR 或使用 --from");
    };
    if let Some(version) = version {
        let path = root
            .join(version.to_string())
            .join(manifest::archive_name(id, version));
        if path.is_file() {
            return Ok((path, version.clone()));
        }
    } else if let Some(versions) = entries(&root)? {
        let mut candidates = Vec::new();
        for entry in versions {
            let entry = entry?;
            if let Some(version) = entry
                .file_name()
                .to_str()
                .and_then(|name| Version::parse(name).ok())
            {
                let path = entry.path().join(manifest::archive_name(id, &version));
                if path.is_file() {
                    candidates.push((version, path));
                }
            }
        }
        if let Some((version, path)) = candidates.into_iter().max_by(|a, b| a.0.cmp(&b.0)) {
            return Ok((path, version));
        }
    }
    err(
        "release",
        format!(
            "在 {} 找不到适用的 {id} 发行包，可用 --from 指定",
            root.display()
        ),
    )
}

fn inventory(root: &Path) -> Result<Inventory> {
    let mut files = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let relative = path.strip_prefix(root).expect("entry is under root");
            if relative == Path::new(RECEIPT) {
                continue;
            }
            let kind = entry.file_type()?;
            let digest = if kind.is_dir() {
                dirs.push(path.clone());
                None
            } else if kind.is_file() {
                Some(archive::digest(&mut File::open(&path)?)?)
            } else {
                return err(
                    "modified",
                    format!("{} 含链接或其他特殊文件，已保留", root.display()),
                );
            };
            files.insert(relative.to_path_buf(), digest);
        }
    }
    Ok(files)
}
