//! 统一插件管理底座（`aigit plugins`）：
//! 统一清单与大包解析、带版本约束的依赖求解、单副本原子切版、全仓对齐与常驻热切换。

pub mod archive;
pub mod deps;
pub mod dev;
pub mod manifest;
pub mod repos;
pub mod skills;
pub mod store;
mod store_ops;
mod text;
mod transaction;

use aigit_core::error::{Error, Result, err};
use archive::{LoadedSource, StagedUnit};
use clap::{Args, Subcommand};
use deps::UnitSpec;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use store::{ApplyReport, PkgStore, resolve_root};
use text::{render_apply, render_check, render_remove, render_rollback};

#[derive(Args)]
pub(crate) struct CommonOpts {
    /// 指定底座安装根目录（默认 AIGIT_INSTALL_ROOT 或 ~/.local/aigit）
    #[arg(long, value_name = "目录")]
    pub install_dir: Option<PathBuf>,
}

#[derive(Subcommand)]
pub(crate) enum PluginsCmd {
    /// 按安装包与总清单一次性安装、升级底座和插件，并同步对齐全部仓库
    Apply {
        /// 安装包路径（.tar.gz、.zip 或已解压目录；支持大包或单插件包）
        #[arg(long, value_name = "路径")]
        from: PathBuf,
        /// 选择清单组合（default、multi、all），默认 default
        #[arg(long, value_name = "组合")]
        set: Option<String>,
        /// 只安装或升级指定单元（可重复或逗号分隔；依赖自动补齐）
        #[arg(long = "only", value_name = "插件", value_delimiter = ',')]
        only: Vec<String>,
        /// 仅预演变更，不写磁盘、不重启服务
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// 允许覆盖同版本或降级到来源中的较低版本
        #[arg(long)]
        force: bool,
        /// 跳过全机仓库登记对齐与常驻服务热重启
        #[arg(long)]
        no_repos: bool,
        /// 跳过同步全局 AI 技能目录
        #[arg(long)]
        no_skills: bool,
        #[command(flatten)]
        opts: CommonOpts,
    },
    /// 安装或升级指定插件及其传递依赖
    Install {
        /// 要安装或升级的插件名（从单插件包安装时可省略）
        ids: Vec<String>,
        /// 安装包或解压目录（默认从 AIGIT_RELEASE_DIR 或 ~/aigit-releases 查找）
        #[arg(long, value_name = "路径")]
        from: Option<PathBuf>,
        /// 仅预演变更，不写磁盘
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// 允许覆盖同版本或降级
        #[arg(long)]
        force: bool,
        /// 跳过全机仓库对齐与常驻重启
        #[arg(long)]
        no_repos: bool,
        /// 跳过同步全局 AI 技能目录
        #[arg(long)]
        no_skills: bool,
        #[command(flatten)]
        opts: CommonOpts,
    },
    /// 卸载插件（存在反向依赖时默认拒绝，加 --cascade 级联卸载）
    Remove {
        /// 要卸载的插件名
        #[arg(required = true)]
        ids: Vec<String>,
        /// 一并卸载依赖它们的上层插件
        #[arg(long)]
        cascade: bool,
        /// 仅预演，不实际删除
        #[arg(short = 'n', long)]
        dry_run: bool,
        #[command(flatten)]
        opts: CommonOpts,
    },
    /// 回退：不带参数按最近一次批量事务整批回退；带插件名回退单个插件
    Rollback {
        /// 要回退的单个插件名（省略时按 tx.json 整批回退）
        id: Option<String>,
        /// 仅预演，不写磁盘
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// 跳过同步仓库与重启常驻服务
        #[arg(long)]
        no_repos: bool,
        #[command(flatten)]
        opts: CommonOpts,
    },
    /// 在 aigit 源码仓内自动生成递增开发版本、编译并热装到全部仓库
    Dev {
        /// 要编译安装的单元名（如 core web card）
        ids: Vec<String>,
        /// 编译安装源码仓中的全部当前平台单元
        #[arg(long)]
        all: bool,
        /// 仅预演，不编译、不写磁盘
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// 跳过全机仓库对齐与常驻重启
        #[arg(long)]
        no_repos: bool,
        /// 跳过同步全局 AI 技能目录
        #[arg(long)]
        no_skills: bool,
        #[command(flatten)]
        opts: CommonOpts,
    },
    /// 列出已安装的核心与插件版本、依赖与仓库列表
    #[command(visible_alias = "ls")]
    List {
        #[command(flatten)]
        opts: CommonOpts,
    },
    /// 核对已安装插件的完整性、稳定入口、接口版本与依赖图一致性
    Check {
        #[command(flatten)]
        opts: CommonOpts,
    },
    /// 直接运行指定插件当前激活版本的程序
    Exec {
        /// 插件名（或 core）
        id: String,
        /// 包内程序名（省略时为 aigit-<插件名>）
        #[arg(long)]
        bin: Option<String>,
        #[command(flatten)]
        opts: CommonOpts,
        #[arg(last = true)]
        args: Vec<OsString>,
    },
}

pub(crate) struct PkgOutput {
    pub value: Value,
    pub text: String,
    pub code: i32,
}

pub(crate) fn run(cmd: PluginsCmd, start: &Path) -> Result<PkgOutput> {
    match cmd {
        PluginsCmd::Apply {
            from,
            set,
            only,
            dry_run,
            force,
            no_repos,
            no_skills,
            opts,
        } => {
            let store = PkgStore::new(resolve_root(opts.install_dir.as_deref(), start)?);
            let source_path = abs_from(start, &from);
            let loaded = LoadedSource::open(&source_path)?;
            let lock = if dry_run { None } else { Some(store.lock()?) };
            let installed = store.installed_specs()?;

            let (requested, staged_map, avail_specs) = match &loaded {
                LoadedSource::Bundle { release, units, .. } => {
                    let req = select_bundle_targets(release, set.as_deref(), &only, &installed)?;
                    let refs: BTreeMap<String, &StagedUnit> =
                        units.iter().map(|(k, v)| (k.clone(), v)).collect();
                    let specs = specs_from(&refs);
                    (req, refs, specs)
                }
                LoadedSource::Single { unit, .. } => {
                    if !only.is_empty() && only.iter().any(|x| x != &unit.manifest.id) {
                        return err(
                            "not_found",
                            format!("单插件包是 {}，不包含 {:?}", unit.manifest.id, only),
                        );
                    }
                    let id = unit.manifest.id.clone();
                    let refs = BTreeMap::from([(id.clone(), unit)]);
                    let specs = specs_from(&refs);
                    (vec![id], refs, specs)
                }
            };

            let order = deps::resolve_install(&requested, &avail_specs, &installed, force)?;
            let apply = store.apply_units(&staged_map, &order, force, dry_run, !no_skills)?;
            drop(lock);
            let daemon_ids = daemon_set(&apply);
            let repo_sync = if no_repos {
                repos::RepoSyncReport::default()
            } else {
                repos::sync_all_repos(&store, &order, &daemon_ids, dry_run)?
            };
            let text = render_apply(&apply, &repo_sync);
            let value = json!({
                "ok": true,
                "dry_run": apply.dry_run,
                "changed": apply.changed,
                "root": apply.root,
                "applied": apply.applied,
                "skills": apply.skills,
                "repos": repo_sync,
            });
            Ok(PkgOutput {
                value,
                text,
                code: 0,
            })
        }
        PluginsCmd::Install {
            ids,
            from,
            dry_run,
            force,
            no_repos,
            no_skills,
            opts,
        } => {
            let store = PkgStore::new(resolve_root(opts.install_dir.as_deref(), start)?);
            let source_path = match from {
                Some(path) => abs_from(start, &path),
                None => find_default_release(start, &ids)?,
            };
            let loaded = LoadedSource::open(&source_path)?;
            let lock = if dry_run { None } else { Some(store.lock()?) };
            let installed = store.installed_specs()?;
            let (requested, staged_map, avail_specs) = match &loaded {
                LoadedSource::Bundle { units, .. } => {
                    if ids.is_empty() {
                        return err(
                            "usage",
                            "从大包安装请指定插件名，或改用 aigit plugins apply --from <路径>",
                        );
                    }
                    let refs: BTreeMap<String, &StagedUnit> =
                        units.iter().map(|(k, v)| (k.clone(), v)).collect();
                    let specs = specs_from(&refs);
                    (ids, refs, specs)
                }
                LoadedSource::Single { unit, .. } => {
                    let id = unit.manifest.id.clone();
                    if !ids.is_empty() && (ids.len() != 1 || ids[0] != id) {
                        return err("not_found", format!("安装包是 {id}，与请求的 {ids:?} 不符"));
                    }
                    let refs = BTreeMap::from([(id.clone(), unit)]);
                    let specs = specs_from(&refs);
                    (vec![id], refs, specs)
                }
            };

            let order = deps::resolve_install(&requested, &avail_specs, &installed, force)?;
            let apply = store.apply_units(&staged_map, &order, force, dry_run, !no_skills)?;
            drop(lock);
            let daemon_ids = daemon_set(&apply);
            let repo_sync = if no_repos {
                repos::RepoSyncReport::default()
            } else {
                repos::sync_all_repos(&store, &order, &daemon_ids, dry_run)?
            };
            let text = render_apply(&apply, &repo_sync);
            let value = json!({
                "ok": true,
                "dry_run": apply.dry_run,
                "changed": apply.changed,
                "root": apply.root,
                "applied": apply.applied,
                "skills": apply.skills,
                "repos": repo_sync,
            });
            Ok(PkgOutput {
                value,
                text,
                code: 0,
            })
        }
        PluginsCmd::Remove {
            ids,
            cascade,
            dry_run,
            opts,
        } => {
            let store = PkgStore::new(resolve_root(opts.install_dir.as_deref(), start)?);
            let report = store.remove_units(&ids, cascade, dry_run)?;
            let text = render_remove(&report);
            Ok(PkgOutput {
                value: serde_json::to_value(&report)?,
                text,
                code: 0,
            })
        }
        PluginsCmd::Rollback {
            id,
            dry_run,
            no_repos,
            opts,
        } => {
            let store = PkgStore::new(resolve_root(opts.install_dir.as_deref(), start)?);
            let report = store.rollback(id.as_deref(), dry_run)?;
            let changed_ids: Vec<String> = report
                .items
                .iter()
                .filter(|i| i.to.is_some())
                .map(|i| i.id.clone())
                .collect();
            let daemon_ids: BTreeSet<String> = report
                .items
                .iter()
                .filter(|i| i.daemon && i.to.is_some())
                .map(|i| i.id.clone())
                .collect();
            let repo_sync = if no_repos {
                repos::RepoSyncReport::default()
            } else {
                repos::sync_all_repos(&store, &changed_ids, &daemon_ids, dry_run)?
            };
            let text = render_rollback(&report, &repo_sync);
            let value = json!({
                "ok": true,
                "dry_run": report.dry_run,
                "changed": report.changed,
                "items": report.items,
                "skills": report.skills,
                "repos": repo_sync,
            });
            Ok(PkgOutput {
                value,
                text,
                code: 0,
            })
        }
        PluginsCmd::Dev {
            ids,
            all,
            dry_run,
            no_repos,
            no_skills,
            opts,
        } => {
            let store = PkgStore::new(resolve_root(opts.install_dir.as_deref(), start)?);
            let outcome = dev::run_dev(&store, start, &ids, all, dry_run, !no_repos, !no_skills)?;
            let text = format!(
                "源码开发版 {}\n{}",
                outcome.version,
                render_apply(&outcome.apply, &outcome.repos)
            );
            let value = json!({
                "ok": true,
                "version": outcome.version,
                "dry_run": outcome.apply.dry_run,
                "changed": outcome.apply.changed,
                "root": outcome.apply.root,
                "applied": outcome.apply.applied,
                "skills": outcome.apply.skills,
                "repos": outcome.repos,
            });
            Ok(PkgOutput {
                value,
                text,
                code: 0,
            })
        }
        PluginsCmd::List { opts } => {
            let store = PkgStore::new(resolve_root(opts.install_dir.as_deref(), start)?);
            let units = store.list()?;
            let tracked = repos::list_repos(store.root())?;
            let text = if units.is_empty() {
                "尚未通过底座安装任何单元".into()
            } else {
                let mut lines: Vec<String> = units
                    .iter()
                    .map(|u| {
                        let deps = if u.requires.is_empty() {
                            String::new()
                        } else {
                            let list = u
                                .requires
                                .iter()
                                .map(|(k, v)| format!("{k} {v}"))
                                .collect::<Vec<_>>()
                                .join(", ");
                            format!("（依赖：{list}）")
                        };
                        let tag = if u.daemon { " [常驻]" } else { "" };
                        format!("{} {}{tag}{deps}", u.id, u.version)
                    })
                    .collect();
                if !tracked.is_empty() {
                    lines.push(format!("已记录仓库：{} 个", tracked.len()));
                }
                lines.join("\n")
            };
            Ok(PkgOutput {
                value: json!({
                    "ok": true,
                    "root": store.root(),
                    "bin_dir": store.bin_dir(),
                    "units": units,
                    "repos": tracked,
                }),
                text,
                code: 0,
            })
        }
        PluginsCmd::Check { opts } => {
            let store = PkgStore::new(resolve_root(opts.install_dir.as_deref(), start)?);
            let report = store.check()?;
            let code = if report.ok { 0 } else { 1 };
            let text = render_check(&report);
            Ok(PkgOutput {
                value: serde_json::to_value(&report)?,
                text,
                code,
            })
        }
        PluginsCmd::Exec {
            id,
            bin,
            opts,
            args,
        } => {
            let store = PkgStore::new(resolve_root(opts.install_dir.as_deref(), start)?);
            let exe = store.executable(&id, bin.as_deref())?;
            let aigit_bin = store.stable_bin("aigit");
            let mut cmd = Command::new(&exe);
            cmd.current_dir(start)
                .args(&args)
                .env("AIGIT_INSTALL_ROOT", store.root());
            if aigit_bin.is_file() {
                cmd.env("AIGIT_EXE", aigit_bin);
            }
            let status = cmd
                .status()
                .map_err(|e| Error::new("exec", format!("运行 {} 失败：{e}", exe.display())))?;
            Ok(PkgOutput {
                value: Value::Null,
                text: String::new(),
                code: status.code().unwrap_or(1),
            })
        }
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
                },
            )
        })
        .collect()
}

fn daemon_set(report: &ApplyReport) -> BTreeSet<String> {
    report
        .applied
        .iter()
        .filter(|a| a.daemon)
        .map(|a| a.id.clone())
        .collect()
}

fn abs_from(start: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        start.join(path)
    }
}

fn find_default_release(start: &Path, ids: &[String]) -> Result<PathBuf> {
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
