//! 底座运维操作：安全卸载（`remove_units`）、单插件/整批回退（`rollback`）与健康检查（`check`）。

use super::deps::{self, UnitSpec};
use super::manifest::{PluginManifest, check_id, version_matches};
use super::skills;
use super::store::{
    CURRENT_FILE, CheckProblem, CheckReport, InstalledUnit, PkgStore, RECEIPT_FILE, Receipt,
    RemoveReport, RollbackReport, RollbackUnit, TX_FILE, TxItem, TxRecord, UnitState,
    check_installed_version, inventory, load_state, read_json, real_dir_exists,
};
use super::transaction::Transaction;
use aigit_core::error::{Error, Result, err};
use semver::Version;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

impl PkgStore {
    /// 反向依赖校验后卸载插件（先删入口和激活记录，再验收据清版本目录）。
    pub fn remove_units(
        &self,
        requested: &[String],
        cascade: bool,
        dry_run: bool,
    ) -> Result<RemoveReport> {
        let _lock = if dry_run { None } else { Some(self.lock()?) };
        let installed = self.installed_specs()?;
        let order = deps::resolve_remove(requested, &installed, cascade)?;
        if dry_run {
            return Ok(RemoveReport {
                dry_run: true,
                changed: !order.is_empty(),
                removed: order,
            });
        }
        // 先校验全部待删目录都未被手工改动，避免删一半才停住。
        let mut plans: Vec<(String, Vec<PathBuf>, Vec<String>)> = Vec::new();
        for id in &order {
            let dir = self.unit_dir(id);
            let (versions, active_bins) = self.prepare_remove_dir(id, &dir)?;
            plans.push((id.clone(), versions, active_bins));
        }

        let mut transaction = Transaction::new(self)?;
        transaction.run(|tx| {
            for (id, versions, active_bins) in &plans {
                tx.switch(id, None, active_bins, &UnitState::default())?;
                for path in versions {
                    tx.take_directory(path)?;
                }
            }
            Ok(())
        })?;
        transaction.finish()?;
        for id in &order {
            let dir = self.unit_dir(id);
            let _ = fs::remove_file(dir.join(CURRENT_FILE));
            let _ = fs::remove_dir(&dir);
        }

        Ok(RemoveReport {
            dry_run: false,
            changed: !order.is_empty(),
            removed: order,
        })
    }

    /// 回退：带 `id` 时回退单个插件到上一激活版本；不带 `id` 时按 `tx.json` 整批回退。
    pub fn rollback(&self, id: Option<&str>, dry_run: bool) -> Result<RollbackReport> {
        let _lock = if dry_run { None } else { Some(self.lock()?) };
        match id {
            Some(target_id) => self.rollback_single(target_id, dry_run),
            None => self.rollback_tx(dry_run),
        }
    }

    fn rollback_single(&self, id: &str, dry_run: bool) -> Result<RollbackReport> {
        check_id(id)?;
        let dir = self.unit_dir(id);
        let mut state = load_state(&dir)?;
        let cur_ver = state.history.pop();
        let Some(prev_ver) = state.history.last().cloned() else {
            return err("no_previous", format!("{id} 没有可回退的上一版本"));
        };
        let prev_manifest = check_installed_version(&dir, id, &prev_ver)?;
        prev_manifest.check_kernel_interface()?;

        let installed = self.installed_specs()?;
        let next_spec = UnitSpec {
            id: id.into(),
            version: prev_ver.clone(),
            requires: prev_manifest.requires.clone(),
        };
        deps::check_switch_compatible(id, &next_spec, &installed)?;

        let item = RollbackUnit {
            id: id.into(),
            from: cur_ver.clone(),
            to: Some(prev_ver.clone()),
            daemon: prev_manifest.daemon,
        };
        if dry_run {
            return Ok(RollbackReport {
                dry_run: true,
                changed: true,
                items: vec![item],
                skills: Vec::new(),
            });
        }

        let old_bins: Vec<String> = cur_ver
            .as_ref()
            .and_then(|v| check_installed_version(&dir, id, v).ok())
            .map(|m| m.entrypoints.into_iter().map(|e| e.name).collect())
            .unwrap_or_default();
        Transaction::new(self)?.run(|tx| tx.switch(id, Some(&prev_manifest), &old_bins, &state))?;
        let synced = skills::sync_unit_skills(id, &dir.join(prev_ver.to_string()), false);
        Ok(RollbackReport {
            dry_run: false,
            changed: true,
            items: vec![item],
            skills: synced,
        })
    }

    fn rollback_tx(&self, dry_run: bool) -> Result<RollbackReport> {
        let tx_path = self.root().join(TX_FILE);
        if !tx_path.is_file() {
            return err("no_previous", "没有可回退的最近一次批量事务记录");
        }
        let tx: TxRecord = read_json(&tx_path)?;
        if tx.schema != 1 {
            return err("state", "不支持的 tx.json 格式");
        }
        if tx.items.is_empty() {
            return err("no_previous", "最近一次批量事务没有可回退的变更");
        }

        // 先构造回退后的完整已装集合并校验全部依赖约束。
        let mut next_installed = self.installed_specs()?;
        let mut targets: Vec<(TxItem, Option<PluginManifest>)> = Vec::new();
        for item in &tx.items {
            check_id(&item.id)?;
            if next_installed.get(&item.id).map(|s| &s.version) != item.to.as_ref() {
                return err("state", format!("{} 已在整批切版后另行变更", item.id));
            }
            match &item.from {
                Some(prev) => {
                    let dir = self.unit_dir(&item.id);
                    let manifest = check_installed_version(&dir, &item.id, prev)?;
                    manifest.check_kernel_interface()?;
                    next_installed.insert(
                        item.id.clone(),
                        UnitSpec {
                            id: item.id.clone(),
                            version: prev.clone(),
                            requires: manifest.requires.clone(),
                        },
                    );
                    targets.push((item.clone(), Some(manifest)));
                }
                None => {
                    next_installed.remove(&item.id);
                    targets.push((item.clone(), None));
                }
            }
        }
        for spec in next_installed.values() {
            for (dep, req) in &spec.requires {
                let Some(actual) = next_installed.get(dep) else {
                    return err(
                        "missing_dependency",
                        format!("整批回退后 {} 缺少依赖 {dep} ({req})", spec.id),
                    );
                };
                if !version_matches(&actual.version, req)? {
                    return err(
                        "dependency_conflict",
                        format!(
                            "整批回退后 {} 要求 {dep} 满足 {req}，但目标版本为 {}",
                            spec.id, actual.version
                        ),
                    );
                }
            }
        }

        let report_items: Vec<RollbackUnit> = targets
            .iter()
            .map(|(it, m)| RollbackUnit {
                id: it.id.clone(),
                from: it.to.clone(),
                to: it.from.clone(),
                daemon: m.as_ref().is_some_and(|x| x.daemon),
            })
            .collect();
        if dry_run {
            return Ok(RollbackReport {
                dry_run: true,
                changed: true,
                items: report_items,
                skills: Vec::new(),
            });
        }

        let mut transaction = Transaction::new(self)?;
        transaction.run(|tx| {
            for (it, target) in targets.iter().rev() {
                let dir = self.unit_dir(&it.id);
                let mut state = load_state(&dir)?;
                let active = state
                    .history
                    .pop()
                    .ok_or_else(|| Error::new("state", "缺少当前版本"))?;
                if state.history.last() != it.from.as_ref() {
                    return err("state", format!("{} 的历史与 tx.json 不符", it.id));
                }
                let old_bins: Vec<_> = check_installed_version(&dir, &it.id, &active)?
                    .entrypoints
                    .into_iter()
                    .map(|e| e.name)
                    .collect();
                tx.switch(&it.id, target.as_ref(), &old_bins, &state)?;
            }
            fs::remove_file(&tx_path)?;
            Ok(())
        })?;
        let mut synced_skills = Vec::new();
        for (it, _) in targets {
            if let Some(prev) = it.from {
                synced_skills.extend(skills::sync_unit_skills(
                    &it.id,
                    &self.unit_dir(&it.id).join(prev.to_string()),
                    false,
                ));
            }
        }
        Ok(RollbackReport {
            dry_run: false,
            changed: true,
            items: report_items,
            skills: synced_skills,
        })
    }

    /// 全面检查已装单元：二进制存在性、稳定入口、接口版本、依赖版本约束。
    pub fn check(&self) -> Result<CheckReport> {
        let units = self.list()?;
        let specs: BTreeMap<String, &InstalledUnit> =
            units.iter().map(|u| (u.id.clone(), u)).collect();
        let mut problems = Vec::new();

        for u in &units {
            let dir = self.unit_dir(&u.id);
            match check_installed_version(&dir, &u.id, &u.version) {
                Ok(manifest) => {
                    if let Err(e) = manifest.check_kernel_interface() {
                        problems.push(CheckProblem {
                            id: u.id.clone(),
                            code: e.code.to_string(),
                            message: e.message,
                        });
                    }
                    for entry in &manifest.entrypoints {
                        let stable = self.stable_bin(&entry.name);
                        let target = u.path.join(&entry.path);
                        let matches = if stable.is_symlink() {
                            stable.canonicalize().is_ok_and(|actual| {
                                target.canonicalize().as_ref().ok() == Some(&actual)
                            })
                        } else {
                            stable.is_file()
                                && super::archive::digest(&mut fs::File::open(&stable)?)?
                                    == super::archive::digest(&mut fs::File::open(&target)?)?
                        };
                        if !matches {
                            problems.push(CheckProblem {
                                id: u.id.clone(),
                                code: "entrypoint".into(),
                                message: format!(
                                    "稳定入口 {} 缺失或与当前版本不符",
                                    stable.display()
                                ),
                            });
                        }
                    }
                }
                Err(e) => {
                    problems.push(CheckProblem {
                        id: u.id.clone(),
                        code: e.code.to_string(),
                        message: e.message,
                    });
                }
            }
            for (dep, req) in &u.requires {
                match specs.get(dep) {
                    None => problems.push(CheckProblem {
                        id: u.id.clone(),
                        code: "missing_dependency".into(),
                        message: format!("插件 {} 依赖未安装的 {dep} ({req})", u.id),
                    }),
                    Some(actual) => match version_matches(&actual.version, req) {
                        Ok(true) => {}
                        Ok(false) => problems.push(CheckProblem {
                            id: u.id.clone(),
                            code: "dependency_conflict".into(),
                            message: format!(
                                "插件 {} 要求 {dep} 满足 {req}，但已装版本为 {}",
                                u.id, actual.version
                            ),
                        }),
                        Err(e) => problems.push(CheckProblem {
                            id: u.id.clone(),
                            code: e.code.to_string(),
                            message: e.message,
                        }),
                    },
                }
            }
        }

        Ok(CheckReport {
            ok: problems.is_empty(),
            root: self.root().to_path_buf(),
            units,
            problems,
        })
    }

    fn prepare_remove_dir(&self, id: &str, dir: &Path) -> Result<(Vec<PathBuf>, Vec<String>)> {
        let state = load_state(dir)?;
        let active_bins = state
            .history
            .last()
            .and_then(|v| check_installed_version(dir, id, v).ok())
            .map(|m| m.entrypoints.into_iter().map(|e| e.name).collect())
            .unwrap_or_default();
        let mut versions = Vec::new();
        if real_dir_exists(dir)? {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                let parsed = entry
                    .file_name()
                    .to_str()
                    .and_then(|n| Version::parse(n).ok());
                if let Some(version) = parsed
                    && real_dir_exists(&path)?
                    && path.join(RECEIPT_FILE).is_file()
                {
                    check_installed_version(dir, id, &version)?;
                    let expected: Receipt = read_json(&path.join(RECEIPT_FILE))?;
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
        Ok((versions, active_bins))
    }
}
