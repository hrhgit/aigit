//! 底座运维操作：安全卸载（`remove_units`）、单插件/整批回退（`rollback`）与健康检查（`check`）。

use super::deps::{self, UnitSpec};
use super::manifest::{PluginManifest, check_id, version_matches};
use super::repos::{self, RepoPlan, RepoSyncReport};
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
        uninstall_repos: bool,
    ) -> Result<RemoveReport> {
        let _lock = if dry_run { None } else { Some(self.lock()?) };
        let installed = self.installed_specs()?;
        let order = deps::resolve_remove(requested, &installed, cascade)?;
        // 先校验全部待删目录都未被手工改动，避免删一半才停住。
        let mut plans: Vec<(String, Vec<PathBuf>, Vec<String>)> = Vec::new();
        for id in &order {
            self.inspect_entries(id)?;
            let dir = self.unit_dir(id);
            let (versions, active_bins) = self.prepare_remove_dir(id, &dir)?;
            plans.push((id.clone(), versions, active_bins));
        }

        let mut plan = RepoPlan::load(self)?;
        plan.forget(&order);
        repos::uninstall(self, &order, uninstall_repos, dry_run)?;
        if dry_run {
            return Ok(RemoveReport {
                dry_run,
                changed: !order.is_empty(),
                removed: order,
            });
        }
        let transaction = Transaction::new(self)?;
        transaction.run(|tx| {
            plan.remember(self, tx)?;
            for (id, versions, active_bins) in &plans {
                tx.switch(id, None, active_bins, &UnitState::default())?;
                for path in versions {
                    tx.take_directory(path)?;
                }
            }
            Ok(())
        })?;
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
    pub fn rollback(
        &self,
        id: Option<&str>,
        dry_run: bool,
        no_repos: bool,
        uninstall_repos: bool,
    ) -> Result<(RollbackReport, RepoSyncReport)> {
        let _lock = if dry_run { None } else { Some(self.lock()?) };
        let items = self.rollback_items(id)?;
        let targets = self.rollback_targets(&items)?;
        let mut restore = Vec::new();
        let mut remove = Vec::new();
        let mut report = RollbackReport {
            dry_run,
            changed: true,
            items: vec![],
            skills: vec![],
        };
        for (it, target) in &targets {
            self.inspect_entries(&it.id)?;
            if target.is_some() {
                restore.push(it.id.clone());
            } else {
                remove.push(it.id.clone());
            }
            report.items.push(RollbackUnit {
                id: it.id.clone(),
                from: it.to.clone(),
                to: it.from.clone(),
                daemon: target.as_ref().is_some_and(|m| m.daemon),
            });
        }
        let mut repos = if no_repos {
            RepoPlan::load(self)?
        } else {
            let daemons = self
                .list()?
                .into_iter()
                .filter(|u| u.daemon)
                .map(|u| u.id)
                .collect();
            RepoPlan::prepare(self, &restore, &daemons)?
        };
        repos.forget(&remove);
        remove.reverse();
        repos::uninstall(self, &remove, uninstall_repos, dry_run)?;
        if !dry_run {
            Transaction::new(self)?.run(|tx| {
                repos.remember(self, tx)?;
                for (it, target) in targets.iter().rev() {
                    let dir = self.unit_dir(&it.id);
                    let mut state = load_state(&dir)?;
                    let active = state
                        .history
                        .pop()
                        .ok_or_else(|| Error::new("state", "缺少当前版本"))?;
                    let old_bins: Vec<_> = check_installed_version(&dir, &it.id, &active)?
                        .entrypoints
                        .into_iter()
                        .map(|e| e.name)
                        .collect();
                    tx.switch(&it.id, target.as_ref(), &old_bins, &state)?;
                }
                if id.is_none() {
                    tx.remove_file(&self.root().join(TX_FILE))?;
                }
                Ok(())
            })?;
            for (it, _) in targets {
                if let Some(prev) = it.from {
                    report.skills.extend(skills::sync_unit_skills(
                        &it.id,
                        &self.unit_dir(&it.id).join(prev.to_string()),
                        false,
                    ));
                }
            }
        }
        let sync = if no_repos {
            RepoSyncReport::default()
        } else {
            repos.align(self, dry_run)
        };
        Ok((report, sync))
    }

    fn rollback_items(&self, id: Option<&str>) -> Result<Vec<TxItem>> {
        if let Some(id) = id {
            check_id(id)?;
            let mut state = load_state(&self.unit_dir(id))?;
            let to = state.history.pop();
            let Some(prev) = state.history.pop() else {
                return err("no_previous", format!("{id} 没有可回退的上一版本"));
            };
            return Ok(vec![TxItem {
                id: id.into(),
                from: Some(prev),
                to,
            }]);
        }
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

        Ok(tx.items)
    }

    fn rollback_targets(&self, items: &[TxItem]) -> Result<Vec<(TxItem, Option<PluginManifest>)>> {
        // 先构造回退后的完整已装集合并校验全部依赖约束。
        let mut next_installed = self.installed_specs()?;
        let mut targets: Vec<(TxItem, Option<PluginManifest>)> = Vec::new();
        for item in items {
            check_id(&item.id)?;
            if next_installed.get(&item.id).map(|s| &s.version) != item.to.as_ref() {
                return err("state", format!("{} 已在整批切版后另行变更", item.id));
            }
            let mut state = load_state(&self.unit_dir(&item.id))?;
            state.history.pop();
            if state.history.last() != item.from.as_ref() {
                return err("state", format!("{} 的历史与 tx.json 不符", item.id));
            }
            match &item.from {
                Some(prev) => {
                    let dir = self.unit_dir(&item.id);
                    let manifest = check_installed_version(&dir, &item.id, prev)?;
                    next_installed.insert(
                        item.id.clone(),
                        UnitSpec {
                            id: item.id.clone(),
                            version: prev.clone(),
                            requires: manifest.requires.clone(),
                            kernel_request: manifest.kernel_request(),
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
        deps::check_interfaces(&next_installed)?;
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

        Ok(targets)
    }

    /// 全面检查已装单元：二进制存在性、稳定入口、接口版本、依赖版本约束。
    pub fn check(&self) -> Result<CheckReport> {
        let units = self.list()?;
        let specs: BTreeMap<String, &InstalledUnit> =
            units.iter().map(|u| (u.id.clone(), u)).collect();
        let mut problems = Vec::new();
        let protocol = specs
            .get("core")
            .and_then(|core| core.kernel_request)
            .unwrap_or(super::manifest::KERNEL_PROTOCOL);

        for u in &units {
            let dir = self.unit_dir(&u.id);
            match check_installed_version(&dir, &u.id, &u.version) {
                Ok(manifest) => {
                    if let Err(e) =
                        deps::check_interface(&u.id, &u.version, u.kernel_request, protocol)
                    {
                        problems.push(CheckProblem {
                            id: u.id.clone(),
                            code: e.code.to_string(),
                            message: e.message,
                        });
                    }
                    for entry in &manifest.entrypoints {
                        let stable = self.stable_bin(&entry.name);
                        let target = u.path.join(&entry.path);
                        let matches = super::maintenance::matches_entry(&stable, &target)?;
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
