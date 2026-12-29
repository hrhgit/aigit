//! 统一本机插件库布局与事务引擎：
//! `~/.local/aigit/{bin/, core/<ver>/, plugins/<id>/<ver>/, tx.json}`。
//!
//! 职责：互斥锁、版本目录落盘、原子批量切换 `current.json` 与 `bin/` 稳定入口、
//! 中途失败自动回滚、按 `tx.json` 或单插件回退、带收据核对的安全卸载与健康检查。

use super::archive::{StagedUnit, digest};
use super::deps::UnitSpec;
use super::manifest::{PluginManifest, check_id, tree_sha256, valid_id};
use super::skills::{self, SkillSyncEntry};
use aigit_core::error::{Error, Result, err};
use aigit_core::platform;
use semver::Version;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub(super) const CURRENT_FILE: &str = "current.json";
pub(super) const TX_FILE: &str = "tx.json";
pub(super) const RECEIPT_FILE: &str = ".aigit-package.json";

type Inventory = BTreeMap<PathBuf, Option<String>>;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct UnitState {
    pub(super) schema: u32,
    pub(super) history: Vec<Version>,
}

impl Default for UnitState {
    fn default() -> Self {
        Self {
            schema: 1,
            history: Vec::new(),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Receipt {
    pub(super) tree_sha256: String,
    pub(super) files: Inventory,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TxRecord {
    pub schema: u32,
    pub items: Vec<TxItem>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TxItem {
    pub id: String,
    pub from: Option<Version>,
    pub to: Option<Version>,
}

#[derive(Clone, Debug, Serialize)]
pub struct InstalledUnit {
    pub id: String,
    pub version: Version,
    pub path: PathBuf,
    pub daemon: bool,
    pub requires: BTreeMap<String, String>,
    pub entrypoints: Vec<String>,
    #[serde(skip)]
    pub kernel_request: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AppliedUnit {
    pub id: String,
    pub from: Option<Version>,
    pub to: Version,
    pub changed: bool,
    pub daemon: bool,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApplyReport {
    pub dry_run: bool,
    pub changed: bool,
    pub root: PathBuf,
    pub applied: Vec<AppliedUnit>,
    pub skills: Vec<SkillSyncEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoveReport {
    pub dry_run: bool,
    pub changed: bool,
    pub removed: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RollbackUnit {
    pub id: String,
    pub from: Option<Version>,
    pub to: Option<Version>,
    pub daemon: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct RollbackReport {
    pub dry_run: bool,
    pub changed: bool,
    pub items: Vec<RollbackUnit>,
    pub skills: Vec<SkillSyncEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CheckProblem {
    pub id: String,
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct CheckReport {
    pub ok: bool,
    pub root: PathBuf,
    pub units: Vec<InstalledUnit>,
    pub problems: Vec<CheckProblem>,
}

/// 解析默认安装根目录：`AIGIT_INSTALL_ROOT` > `~/.local/aigit`。
pub fn default_root() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("AIGIT_INSTALL_ROOT").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(raw));
    }
    platform::home_dir().map(|home| home.join(".local").join("aigit"))
}

/// 解析安装根目录：`explicit` > `AIGIT_INSTALL_ROOT` > `~/.local/aigit`。
pub fn resolve_root(explicit: Option<&Path>, start: &Path) -> Result<PathBuf> {
    let raw = match explicit {
        Some(path) => path.to_path_buf(),
        None => default_root().ok_or_else(|| {
            Error::new(
                "install_dir",
                "找不到用户目录，请通过 --install-dir 指定安装根目录",
            )
        })?,
    };
    Ok(if raw.is_absolute() {
        raw
    } else {
        start.join(raw)
    })
}

pub struct PkgStore {
    root: PathBuf,
}

impl PkgStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.root.join("bin")
    }

    pub fn unit_dir(&self, id: &str) -> PathBuf {
        if id == "core" {
            self.root.join("core")
        } else {
            self.root.join("plugins").join(id)
        }
    }

    pub fn stable_bin(&self, name: &str) -> PathBuf {
        self.bin_dir()
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }

    /// 列出全部已激活单元（含 `core` 与所有插件）。
    pub fn list(&self) -> Result<Vec<InstalledUnit>> {
        let mut units = Vec::new();
        if let Some(u) = self.read_active("core")? {
            units.push(u);
        }
        let plugins_dir = self.root.join("plugins");
        if real_dir_exists(&plugins_dir)? {
            for entry in fs::read_dir(&plugins_dir)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(id) = name.to_str().filter(|s| valid_id(s)) else {
                    continue;
                };
                if entry.file_type()?.is_dir()
                    && let Some(u) = self.read_active(id)?
                {
                    units.push(u);
                }
            }
        }
        units.sort_by(|a, b| match (a.id.as_str(), b.id.as_str()) {
            ("core", "core") => std::cmp::Ordering::Equal,
            ("core", _) => std::cmp::Ordering::Less,
            (_, "core") => std::cmp::Ordering::Greater,
            (x, y) => x.cmp(y),
        });
        Ok(units)
    }

    /// 供依赖求解器使用的当前已激活版本表。
    pub fn installed_specs(&self) -> Result<BTreeMap<String, UnitSpec>> {
        let mut map = BTreeMap::new();
        for unit in self.list()? {
            map.insert(
                unit.id.clone(),
                UnitSpec {
                    id: unit.id,
                    version: unit.version,
                    requires: unit.requires,
                    kernel_request: unit.kernel_request,
                },
            );
        }
        Ok(map)
    }

    /// 获取指定插件当前激活版本的某个可执行文件路径。
    pub fn executable(&self, id: &str, bin: Option<&str>) -> Result<PathBuf> {
        check_id(id)?;
        let dir = self.unit_dir(id);
        let state = load_state(&dir)?;
        let Some(version) = state.history.last() else {
            return err("not_installed", format!("未安装 {id}"));
        };
        let manifest = check_installed_version(&dir, id, version)?;
        let default_name = if id == "core" {
            "aigit".to_string()
        } else {
            format!("aigit-{id}")
        };
        manifest.executable(&dir.join(version.to_string()), bin.unwrap_or(&default_name))
    }

    /// 原子批量安装/升级 `order` 中列出的单元（由调用方先经 `deps::resolve_install` 排好拓扑序）。
    pub(super) fn apply_units(
        &self,
        staged: &BTreeMap<String, &StagedUnit>,
        plan: &super::deps::InstallPlan,
        repairs: &[super::maintenance::Repair],
        options: &super::install::Options,
        repos: Option<&super::repos::RepoPlan>,
    ) -> Result<ApplyReport> {
        // 调用方从读取已装版本到完成切换一直持有安装锁。
        let order = &plan.order;
        let force = options.force;
        let mut applied = Vec::new();

        // 1. 预检全部单元的现有状态（干跑直接汇报，不碰磁盘）。
        let mut before_map: BTreeMap<String, (UnitState, Vec<String>)> = BTreeMap::new();
        for id in order {
            let unit = staged
                .get(id)
                .ok_or_else(|| Error::new("not_found", format!("暂存源中缺少 {id}")))?;
            let dir = self.unit_dir(id);
            let state = load_state(&dir)?;
            let prev = state.history.last().cloned();
            let prev_bins = prev
                .as_ref()
                .and_then(|v| check_installed_version(&dir, id, v).ok())
                .map(|m| m.entrypoints.into_iter().map(|e| e.name).collect())
                .unwrap_or_default();
            let changed = prev.as_ref() != Some(&unit.manifest.version) || force;
            before_map.insert(id.clone(), (state, prev_bins));
            applied.push(AppliedUnit {
                id: id.clone(),
                from: prev,
                to: unit.manifest.version.clone(),
                changed,
                daemon: unit.manifest.daemon,
                path: dir.join(unit.manifest.version.to_string()),
            });
        }

        let changed = !repairs.is_empty() || applied.iter().any(|u| u.changed);
        if !options.dry_run {
            let transaction = super::transaction::Transaction::new(self)?;
            let tx_items = AppliedUnit::version_changes(&applied);
            transaction.run(|tx| {
                for id in order {
                    self.stage_version_dir(id, staged[id], force, tx)?;
                }
                if let Some(plan) = repos {
                    plan.remember(self, tx)?;
                }
                for id in order {
                    let (old_state, old_bins) = &before_map[id];
                    let manifest = &staged[id].manifest;
                    let mut next = old_state.clone();
                    next.activate(&manifest.version);
                    tx.switch(id, Some(manifest), old_bins, &next)?;
                }
                // 同版重跑也截短之前积下的长历史。目录只能在整笔提交后删。
                for id in plan.targets.iter().filter(|id| !order.contains(id)) {
                    let dir = self.unit_dir(id);
                    let mut state = load_state(&dir)?;
                    if state.trim_history() {
                        tx.write_json(&dir.join(CURRENT_FILE), &state)?;
                    }
                }
                for repair in repairs {
                    tx.publish(&repair.target, &repair.link)?;
                }
                if !tx_items.is_empty() {
                    tx.write_json(
                        &self.root.join(TX_FILE),
                        &TxRecord {
                            schema: 1,
                            items: tx_items,
                        },
                    )?;
                }
                Ok(())
            })?;
        }
        let mut skills = Vec::new();
        if !options.no_skills {
            for unit in &applied {
                let src = if options.dry_run {
                    &staged[&unit.id].dir
                } else {
                    &unit.path
                };
                skills.extend(skills::sync_unit_skills(&unit.id, src, options.dry_run));
            }
        }
        Ok(ApplyReport {
            dry_run: options.dry_run,
            changed,
            root: self.root.clone(),
            applied,
            skills,
        })
    }

    fn read_active(&self, id: &str) -> Result<Option<InstalledUnit>> {
        let dir = self.unit_dir(id);
        let state = load_state(&dir)?;
        let Some(version) = state.history.last() else {
            return Ok(None);
        };
        let manifest = check_installed_version(&dir, id, version)?;
        Ok(Some(InstalledUnit {
            id: id.to_string(),
            version: version.clone(),
            kernel_request: manifest.kernel_request(),
            path: dir.join(version.to_string()),
            daemon: manifest.daemon,
            requires: manifest.requires,
            entrypoints: manifest.entrypoints.into_iter().map(|e| e.name).collect(),
        }))
    }

    fn stage_version_dir(
        &self,
        id: &str,
        unit: &StagedUnit,
        force: bool,
        tx: &mut super::transaction::Transaction<'_>,
    ) -> Result<()> {
        let dir = self.unit_dir(id);
        fs::create_dir_all(&dir)?;
        let dest = dir.join(unit.manifest.version.to_string());
        if real_dir_exists(&dest)? {
            let receipt_path = dest.join(RECEIPT_FILE);
            let receipt: Receipt = read_json(&receipt_path)?;
            if inventory(&dest)? != receipt.files {
                return err("modified", format!("{} 含手动修改，已保留", dest.display()));
            }
            if receipt.tree_sha256.eq_ignore_ascii_case(&unit.sha256) {
                return Ok(());
            }
            if !force {
                return err(
                    "version",
                    format!(
                        "{id} {} 已存在且内容摘要不同（开发重装请用 --force 或递增版本号）",
                        unit.manifest.version
                    ),
                );
            }
        }

        let stage = tempfile::Builder::new()
            .prefix(".stage-")
            .tempdir_in(&dir)?;
        let content = stage.path().join("pkg");
        copy_dir_no_symlinks(&unit.dir, &content)?;
        let manifest = PluginManifest::load(&content, Some(id))?;
        manifest.make_executable(&content)?;
        let receipt = Receipt {
            tree_sha256: tree_sha256(&content)?,
            files: inventory(&content)?,
        };
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(content.join(RECEIPT_FILE))?;
        f.write_all(&serde_json::to_vec(&receipt)?)?;
        f.sync_all()?;
        drop(f);
        if receipt.tree_sha256 != unit.sha256 {
            return err("checksum", format!("暂存时 {id} 的内容已变化"));
        }
        tx.replace_directory(&content, &dest)
    }

    pub(super) fn lock(&self) -> Result<platform::LockGuard> {
        fs::create_dir_all(&self.root)?;
        real_dir_exists(&self.root)?;
        real_dir_exists(&self.bin_dir())?;
        let lock = platform::LockGuard::take(&self.root.join(".lock"))?;
        super::transaction::recover(&self.root)?;
        platform::clear_retired_entries(&self.bin_dir());
        self.clear_stages()?;
        Ok(lock)
    }
}

pub(super) fn real_dir_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => Ok(true),
        Ok(_) => err("install_dir", format!("{} 不是普通目录", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn load_state(dir: &Path) -> Result<UnitState> {
    if !real_dir_exists(dir)? {
        return Ok(UnitState::default());
    }
    match fs::read(dir.join(CURRENT_FILE)) {
        Ok(bytes) => {
            let state: UnitState = serde_json::from_slice(&bytes).map_err(|e| {
                Error::new("state", format!("{} 的安装记录无效：{e}", dir.display()))
            })?;
            if state.schema != 1 {
                return err("state", format!("{} 的安装记录格式不受支持", dir.display()));
            }
            Ok(state)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(UnitState::default()),
        Err(e) => Err(e.into()),
    }
}

pub fn save_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    serde_json::to_writer_pretty(&mut temp, value)?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

pub(super) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&fs::read(path)?)
        .map_err(|e| Error::new("state", format!("{} 无效：{e}", path.display())))
}

pub(super) fn check_installed_version(
    dir: &Path,
    id: &str,
    version: &Version,
) -> Result<PluginManifest> {
    let path = dir.join(version.to_string());
    if !real_dir_exists(&path)?
        || !fs::symlink_metadata(path.join(RECEIPT_FILE)).is_ok_and(|m| m.is_file())
    {
        return err("state", format!("找不到已安装的 {id} {version}"));
    }
    let manifest = PluginManifest::load(&path, Some(id))?;
    if manifest.version != *version {
        return err("state", format!("{id} 的清单版本与安装目录 {version} 不符"));
    }
    Ok(manifest)
}

fn copy_dir_no_symlinks(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let meta = fs::symlink_metadata(&src_path)?;
        if meta.file_type().is_symlink() {
            return err(
                "archive",
                format!("拒绝复制符号链接：{}", src_path.display()),
            );
        }
        let dst_path = dst.join(entry.file_name());
        if meta.is_dir() {
            copy_dir_no_symlinks(&src_path, &dst_path)?;
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path)?;
            if platform::is_executable(&meta) {
                platform::make_executable(&dst_path)?;
            }
        }
    }
    Ok(())
}

pub(super) fn inventory(root: &Path) -> Result<Inventory> {
    let mut files = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let relative = path.strip_prefix(root).expect("entry is under root");
            if relative == Path::new(RECEIPT_FILE) {
                continue;
            }
            let kind = entry.file_type()?;
            let entry_hash = if kind.is_dir() {
                dirs.push(path.clone());
                None
            } else if kind.is_file() {
                Some(digest(&mut File::open(&path)?)?)
            } else {
                return err(
                    "modified",
                    format!("{} 含链接或其他特殊文件，已保留", root.display()),
                );
            };
            files.insert(relative.to_path_buf(), entry_hash);
        }
    }
    Ok(files)
}

impl AppliedUnit {
    fn version_changes(applied: &[Self]) -> Vec<TxItem> {
        applied
            .iter()
            .filter(|a| a.from.as_ref() != Some(&a.to))
            .map(|a| TxItem {
                id: a.id.clone(),
                from: a.from.clone(),
                to: Some(a.to.clone()),
            })
            .collect()
    }
}
