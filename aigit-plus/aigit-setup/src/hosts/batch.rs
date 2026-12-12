//! 多工作目录批量宿主探测：
//! - 同一家宿主对所有目录都一样的查询（程序在不在 PATH、插件包位置、全局配置/列表）只做一次；
//! - 四家宿主的全局探测并行执行，各目录的项目级检查用 `map_parallel`（复用 `aigit-plugin-kit`
//!   并发原语，默认上限 8）并行执行并严格保持原有顺序。

use super::{Host, HostInspection, agy, claude, codex, dsh, find_package};
use crate::parallel::map_parallel;
use crate::platform;
use std::path::{Path, PathBuf};

/// 单家宿主在本次扫描里的探测结果（保序）。
#[derive(Debug, Clone)]
pub struct HostReport {
    pub host: Host,
    /// 宿主程序在 PATH 上时为 `Some`，否则 `None`。
    pub probe: Option<HostProbed>,
}

/// 一家已找到程序的宿主的探测快照。
#[derive(Debug, Clone)]
pub struct HostProbed {
    /// 非逐目录场景（全局 / 仅支持全局的宿主 / 裸仓无工作目录）的单份检查结果。
    pub single: HostInspection,
    /// 逐工作目录的检查结果，与 `workdirs` 一一对应并保序；
    /// 仅当 `include_dirs && host.supports_project() && !workdirs.is_empty()` 时填充。
    pub per_dir: Vec<HostInspection>,
}

/// 批量扫描 `Host::ALL` 在 `workdirs` 下的只读状态，严格保持 `Host::ALL` 与 `workdirs` 顺序。
///
/// `include_dirs` 为 `true` 时，对支持项目级的宿主（`claude`、`agy`）并行检查全部 `workdirs`；
/// 为 `false`（例如 `--global`）时只做一次宿主级检查，不遍历目录。
pub fn scan_all(
    workdirs: &[PathBuf],
    fallback_dir: Option<&Path>,
    dsh_profiles: &[String],
    include_dirs: bool,
) -> Vec<HostReport> {
    map_parallel(&Host::ALL, |&host| HostReport {
        host,
        probe: scan_host(host, workdirs, fallback_dir, dsh_profiles, include_dirs),
    })
}

/// 扫描单家宿主（供批量扫描和增量刷新共用）。
pub fn scan_host(
    host: Host,
    workdirs: &[PathBuf],
    fallback_dir: Option<&Path>,
    dsh_profiles: &[String],
    include_dirs: bool,
) -> Option<HostProbed> {
    let program = platform::find_program(host.as_str())?;
    let primary_dir = workdirs.first().map(PathBuf::as_path).or(fallback_dir);
    let (package, searched_packages) = match find_package(host, primary_dir) {
        Ok(p) => (Some(p), Vec::new()),
        Err(searched) => (None, searched),
    };
    let check_dirs = include_dirs && host.supports_project() && !workdirs.is_empty();
    match host {
        Host::Claude => {
            let global = claude::ClaudeGlobal::probe(
                program,
                package,
                searched_packages,
                workdirs,
                primary_dir,
            );
            if check_dirs {
                let per_dir = map_parallel(workdirs, |dir| global.inspect_dir(Some(dir.as_path())));
                let single = per_dir[0].clone();
                Some(HostProbed { single, per_dir })
            } else {
                let single = global.inspect_dir(primary_dir);
                Some(HostProbed {
                    single,
                    per_dir: Vec::new(),
                })
            }
        }
        Host::Agy => {
            let global = agy::AgyGlobal::probe(program, package, searched_packages, primary_dir);
            if check_dirs {
                let per_dir = map_parallel(workdirs, |dir| global.inspect_dir(Some(dir.as_path())));
                let single = per_dir[0].clone();
                Some(HostProbed { single, per_dir })
            } else {
                let single = global.inspect_dir(primary_dir);
                Some(HostProbed {
                    single,
                    per_dir: Vec::new(),
                })
            }
        }
        Host::Codex => {
            let single = codex::inspect(program, package, searched_packages, primary_dir);
            Some(HostProbed {
                single,
                per_dir: Vec::new(),
            })
        }
        Host::Dsh => {
            let single = dsh::inspect(program, package, searched_packages, dsh_profiles);
            Some(HostProbed {
                single,
                per_dir: Vec::new(),
            })
        }
    }
}

/// 在 `setup` 执行完部分 `InstallHost` 步骤后，只增量刷新被改动过的宿主/目录，
/// 避免把未改动过的几十个目录全部重新扫一遍。
pub fn refresh_touched(
    scan: &mut [HostReport],
    workdirs: &[PathBuf],
    fallback_dir: Option<&Path>,
    dsh_profiles: &[String],
    global: bool,
    touched: &[(Host, Option<PathBuf>)],
) {
    if touched.is_empty() {
        return;
    }
    for report in scan.iter_mut() {
        let host = report.host;
        let host_touched: Vec<&Option<PathBuf>> = touched
            .iter()
            .filter(|(h, _)| *h == host)
            .map(|(_, d)| d)
            .collect();
        if host_touched.is_empty() {
            continue;
        }
        if global || !host.supports_project() || workdirs.is_empty() {
            report.probe = scan_host(host, workdirs, fallback_dir, dsh_profiles, false);
            continue;
        }
        let touched_indices: Vec<usize> = workdirs
            .iter()
            .enumerate()
            .filter(|(_, wd)| {
                host_touched
                    .iter()
                    .any(|td| td.as_deref().is_some_and(|p| platform::same_path(wd, p)))
            })
            .map(|(idx, _)| idx)
            .collect();
        if touched_indices.is_empty() {
            continue;
        }
        let touched_dirs: Vec<PathBuf> = touched_indices
            .iter()
            .map(|&i| workdirs[i].clone())
            .collect();
        let Some(refreshed) = scan_host(host, &touched_dirs, fallback_dir, dsh_profiles, true)
        else {
            continue;
        };
        if let Some(probed) = report.probe.as_mut()
            && probed.per_dir.len() == workdirs.len()
        {
            for (&orig_idx, updated) in touched_indices.iter().zip(refreshed.per_dir) {
                probed.per_dir[orig_idx] = updated;
            }
            probed.single = probed.per_dir[0].clone();
        } else {
            report.probe = scan_host(host, workdirs, fallback_dir, dsh_profiles, true);
        }
    }
}
