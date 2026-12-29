//! 统一插件管理底座（`aigit plugins`）：
//! 统一清单与大包解析、带版本约束的依赖求解、单副本原子切版、全仓对齐与常驻热切换。

pub mod archive;
pub mod deps;
pub mod dev;
mod install;
mod maintenance;
pub mod manifest;
pub mod repos;
pub mod skills;
pub mod store;
mod store_ops;
mod text;
mod transaction;

use aigit_core::error::{Error, Result};
use clap::{Args, Subcommand};
use install::{Options, abs_from, find_default_release};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use store::{PkgStore, resolve_root};
use text::{render_check, render_remove, render_rollback};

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
        /// 仅预演变更，不写磁盘、不切换服务
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// 允许覆盖同版本或降级到来源中的较低版本
        #[arg(long)]
        force: bool,
        /// 跳过全机仓库登记对齐与常驻服务核对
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
        /// 跳过全机仓库对齐与常驻服务核对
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
        /// 逐仓库调用将移除插件的 uninstall（可能清理远端引用）
        #[arg(long)]
        uninstall_repos: bool,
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
        /// 逐仓库调用将移除插件的 uninstall（可能清理远端引用）
        #[arg(long)]
        uninstall_repos: bool,
        /// 跳过同步仓库与核对常驻服务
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
        /// 跳过全机仓库对齐与常驻服务核对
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

impl PkgOutput {
    fn aligned(mut value: Value, mut text: String, repos: repos::RepoSyncReport) -> Self {
        let failed = repos.error.is_some()
            || repos
                .synced
                .iter()
                .flat_map(|r| &r.plugins)
                .any(|p| p.warning.is_some());
        value["ok"] = json!(!failed);
        value["repos"] = json!(repos);
        if failed {
            let message = "程序已切换，部分仓库未对齐。请按当前版本重跑 plugins apply 补齐";
            value["installed"] = json!(true);
            value["error"] = json!("repo_alignment");
            value["message"] = json!(message);
            text.push_str(&format!("\n{message}"));
            if let Some(error) = repos.error {
                text.push_str(&format!("\n{error}"));
            }
        }
        Self {
            value,
            text,
            code: if failed { 3 } else { 0 },
        }
    }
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
            Options {
                force,
                dry_run,
                no_repos,
                no_skills,
            }
            .install_package(&store, &source_path, only, set.as_deref(), true)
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
            Options {
                force,
                dry_run,
                no_repos,
                no_skills,
            }
            .install_package(&store, &source_path, ids, None, false)
        }
        PluginsCmd::Remove {
            ids,
            cascade,
            uninstall_repos,
            dry_run,
            opts,
        } => {
            let store = PkgStore::new(resolve_root(opts.install_dir.as_deref(), start)?);
            let report = store.remove_units(&ids, cascade, dry_run, uninstall_repos)?;
            let text = render_remove(&report);
            Ok(PkgOutput {
                value: serde_json::to_value(&report)?,
                text,
                code: 0,
            })
        }
        PluginsCmd::Rollback {
            id,
            uninstall_repos,
            dry_run,
            no_repos,
            opts,
        } => {
            let store = PkgStore::new(resolve_root(opts.install_dir.as_deref(), start)?);
            let (report, sync) =
                store.rollback(id.as_deref(), dry_run, no_repos, uninstall_repos)?;
            let text = render_rollback(&report, &sync);
            Ok(PkgOutput::aligned(
                serde_json::to_value(report)?,
                text,
                sync,
            ))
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
            dev::run_dev(
                &store,
                start,
                &ids,
                all,
                Options {
                    force: true,
                    dry_run,
                    no_repos,
                    no_skills,
                },
            )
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
