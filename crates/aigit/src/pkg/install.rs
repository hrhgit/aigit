use super::{
    PkgOutput,
    archive::{LoadedSource, StagedUnit},
    deps::{self, UnitSpec},
    manifest,
    repos::RepoPlan,
    store::PkgStore,
    text::render_apply,
};
use aigit_core::error::{Error, Result, err};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub(super) struct Options {
    pub force: bool,
    pub dry_run: bool,
    pub no_repos: bool,
    pub no_skills: bool,
}

impl Options {
    pub fn install_package(
        self,
        store: &PkgStore,
        source: &Path,
        ids: Vec<String>,
        set: Option<&str>,
        apply: bool,
    ) -> Result<PkgOutput> {
        match LoadedSource::open(source)? {
            LoadedSource::Bundle {
                release,
                units,
                _stage,
            } => {
                let staged = units.iter().map(|(id, u)| (id.clone(), u)).collect();
                self.install(store, staged, |installed| {
                    if apply {
                        select_bundle_targets(&release, set, &ids, installed)
                    } else if ids.is_empty() {
                        err(
                            "usage",
                            "从大包安装请指定插件名，或改用 aigit plugins apply --from <路径>",
                        )
                    } else {
                        Ok(ids)
                    }
                })
            }
            LoadedSource::Single { unit, _stage } => {
                let id = unit.manifest.id.clone();
                if ids.iter().any(|name| *name != id) || (!apply && ids.len() > 1) {
                    return err("not_found", format!("安装包是 {id}，与请求的 {ids:?} 不符"));
                }
                self.install(store, BTreeMap::from([(id.clone(), &unit)]), |_| {
                    Ok(vec![id])
                })
            }
        }
    }

    // 三种来源在这里拿安装锁，按当下的已装集合重新求解，核对使用者后统一切换。
    pub fn install(
        self,
        store: &PkgStore,
        staged: BTreeMap<String, &StagedUnit>,
        select: impl FnOnce(&BTreeMap<String, UnitSpec>) -> Result<Vec<String>>,
    ) -> Result<PkgOutput> {
        let _lock = if self.dry_run {
            None
        } else {
            Some(store.lock()?)
        };
        let installed = store.installed_specs()?;
        let requested = select(&installed)?;
        let plan = deps::resolve_install(&requested, &specs_from(&staged), &installed, self.force)?;
        let mut repairs = Vec::new();
        for id in &plan.targets {
            let entries = store.inspect_entries(id)?;
            if !plan.order.contains(id) {
                repairs.extend(entries);
            }
        }
        let repos = if self.no_repos {
            None
        } else {
            let daemons: BTreeSet<_> = store
                .list()?
                .into_iter()
                .filter(|u| u.daemon)
                .map(|u| u.id)
                .collect();
            Some(RepoPlan::prepare(store, &plan.targets, &daemons)?)
        };
        let report = store.apply_units(&staged, &plan, &repairs, &self, repos.as_ref())?;
        let sync = repos
            .map(|plan| plan.align(store, self.dry_run))
            .unwrap_or_default();
        let mut text = render_apply(&report, &sync);
        let mut value = serde_json::to_value(&report)?;
        if !repairs.is_empty() {
            let names = repairs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>();
            text.push_str(&format!("\n修复入口：{}", names.join("、")));
            value["repaired"] = serde_json::json!(names);
        }
        // 此时入口已提交，清理失败不能使安装脚本跳过 PATH。
        if !self.dry_run {
            let mut warnings = Vec::new();
            for id in &plan.targets {
                if let Err(e) = store.collect_versions(id) {
                    let warning = format!("{id} 清理旧版本失败：{e}");
                    text.push_str(&format!("\n{warning}"));
                    warnings.push(warning);
                }
            }
            if !warnings.is_empty() {
                value["cleanup_warnings"] = serde_json::json!(warnings);
            }
        }
        Ok(PkgOutput::aligned(value, text, sync))
    }
}

fn select_bundle_targets(
    release: &manifest::ReleaseManifest,
    set: Option<&str>,
    only: &[String],
    installed: &BTreeMap<String, UnitSpec>,
) -> Result<Vec<String>> {
    if !only.is_empty() {
        let mut out = Vec::new();
        for id in only {
            let id = id.trim();
            if id.is_empty() {
                continue;
            }
            if id != "core" && !release.plugins.contains_key(id) {
                return err("not_found", format!("安装包中不包含单元 {id}"));
            }
            if !out.iter().any(|x| x == id) {
                out.push(id.to_string());
            }
        }
        return Ok(out);
    }

    let mut chosen: Vec<String> = vec!["core".into()];
    let set_name = set.unwrap_or("default");
    if set_name == "all" {
        for id in release.plugins.keys() {
            chosen.push(id.clone());
        }
    } else if let Some(members) = release.sets.get(set_name) {
        for id in members {
            if release.plugins.contains_key(id) && !chosen.contains(id) {
                chosen.push(id.clone());
            }
        }
    } else {
        return err(
            "usage",
            format!(
                "发行清单中没有组合 {set_name:?}（可选：{:?} 或 \"all\"）",
                release.sets.keys().collect::<Vec<_>>()
            ),
        );
    }

    // 同时把本机已安装且在当前清单里的插件一并纳入升级。
    for id in installed.keys() {
        if id != "core" && release.plugins.contains_key(id) && !chosen.contains(id) {
            chosen.push(id.clone());
        }
    }
    Ok(chosen)
}

fn specs_from(units: &BTreeMap<String, &StagedUnit>) -> BTreeMap<String, UnitSpec> {
    units
        .iter()
        .map(|(k, u)| {
            (
                k.clone(),
                UnitSpec {
                    id: u.manifest.id.clone(),
                    version: u.manifest.version.clone(),
                    requires: u.manifest.requires.clone(),
                    kernel_request: u.manifest.kernel_request(),
                },
            )
        })
        .collect()
}

pub(super) fn abs_from(start: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        start.join(path)
    }
}

pub(super) fn find_default_release(start: &Path, ids: &[String]) -> Result<PathBuf> {
    let base = std::env::var_os("AIGIT_RELEASE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| aigit_core::platform::home_dir().map(|h| h.join("aigit-releases")))
        .ok_or_else(|| Error::new("release", "请用 --from 指定安装包或设置 AIGIT_RELEASE_DIR"))?;
    let base = abs_from(start, &base);
    if base.join("release.json").is_file() {
        return Ok(base);
    }
    if ids.len() == 1 {
        let dir = base.join("plugins").join(&ids[0]);
        if dir.is_dir() {
            let mut best: Option<(semver::Version, PathBuf)> = None;
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                if let Some(ver) = entry
                    .file_name()
                    .to_str()
                    .and_then(|n| semver::Version::parse(n).ok())
                {
                    let ext = if std::env::consts::EXE_SUFFIX == ".exe" {
                        "zip"
                    } else {
                        "tar.gz"
                    };
                    let archive = entry.path().join(format!(
                        "aigit-{}-{ver}-{}.{ext}",
                        ids[0],
                        manifest::TARGET
                    ));
                    if archive.is_file() && best.as_ref().is_none_or(|(b, _)| ver > *b) {
                        best = Some((ver, archive));
                    }
                }
            }
            if let Some((_, p)) = best {
                return Ok(p);
            }
        }
    }
    err(
        "release",
        format!(
            "在 {} 找不到适用的安装包，请通过 --from 指定",
            base.display()
        ),
    )
}
