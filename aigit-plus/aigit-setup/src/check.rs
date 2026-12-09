//! `aigit setup --check`：只读检查中心、插件登记与 PATH、宿主 hook、版本一致性（`--version --json`）。

use crate::config::{self, Plugin, Role, SavedConfig};
use crate::hosts::{self, HostInspection};
use crate::plugins::{self, PluginInspection};
use crate::repo::{self, CenterState, RepoContext};
use crate::{PROGRAM, Result, VERSION, platform};
use aigit_plugin_kit::{aigit, git};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// `--check` 的参数。
pub struct CheckOpts {
    pub start: PathBuf,
    pub role: Option<Role>,
    pub only: Option<Vec<String>>,
    pub skip: Option<Vec<String>>,
    pub global: bool,
}

/// 单个程序的 `--version --json` 检查状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionStatus {
    Ok,
    Unknown,
    Missing,
}

/// 单个程序的版本信息。
#[derive(Debug, Clone, Serialize)]
pub struct ProgramVersion {
    pub program: String,
    pub on_path: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub status: VersionStatus,
}

/// 版本不一致项。
#[derive(Debug, Clone, Serialize)]
pub struct VersionMismatch {
    pub program: String,
    pub version: String,
    pub expected: String,
}

/// 版本一致性汇总。
#[derive(Debug, Clone, Serialize)]
pub struct VersionSummary {
    pub consistent: bool,
    pub expected: Option<String>,
    pub aigit: ProgramVersion,
    pub setup: ProgramVersion,
    pub plugins: Vec<ProgramVersion>,
    pub mismatches: Vec<VersionMismatch>,
    pub unknown: Vec<String>,
}

/// 单个插件的检查项（固定 JSON 字段）。
#[derive(Debug, Clone, Serialize)]
pub struct PluginCheck {
    pub name: String,
    pub program: String,
    pub on_path: bool,
    pub path: Option<String>,
    pub registered: bool,
    pub missing_points: Vec<String>,
    pub version: Option<String>,
    pub version_status: VersionStatus,
    pub ok: bool,
    pub problem: Option<String>,
    pub hint: Option<String>,
}

/// 单个宿主的检查项（固定 JSON 字段）。
#[derive(Debug, Clone, Serialize)]
pub struct HostCheck {
    pub name: String,
    pub program: String,
    pub package: Option<String>,
    pub supports_project: bool,
    pub installed: bool,
    pub scope: Option<String>,
    pub ok: bool,
    pub note: Option<String>,
    pub problem: Option<String>,
    pub hint: Option<String>,
}

/// `--check` 的完整只读检查报告。
#[derive(Debug, Clone, Serialize)]
pub struct CheckReport {
    pub ok: bool,
    pub mode: &'static str,
    pub role: Role,
    pub configured_role: Option<Role>,
    pub global: bool,
    pub center: CenterState,
    pub plugins: Vec<PluginCheck>,
    pub hosts: Vec<HostCheck>,
    pub versions: VersionSummary,
    pub problems: Vec<String>,
}

/// 执行只读检查，绝不修改仓库或全局配置。
pub fn run_check(opts: &CheckOpts) -> Result<CheckReport> {
    let ctx = RepoContext::inspect(&opts.start)?;
    let saved = SavedConfig::load(ctx.git.as_ref())?;
    let resolved = config::resolve(
        &saved,
        opts.role,
        opts.only.as_deref(),
        opts.skip.as_deref(),
    )?;

    let center = repo::inspect_center(&ctx);
    let mut problems = Vec::new();
    if !center.ok {
        problems.push(
            center
                .problem
                .clone()
                .unwrap_or_else(|| "aigit 中心未就绪".into()),
        );
    }

    let aigit_ver = probe_aigit_version();
    if !aigit_ver.on_path {
        problems.push("PATH 上找不到程序 aigit".into());
    }
    let setup_ver = own_setup_version();

    let mut plugin_checks = Vec::new();
    let mut plugin_versions = Vec::new();
    for &plugin in &resolved.plugins {
        let insp = plugins::inspect_plugin(&ctx, plugin, resolved.role)?;
        let ver = probe_binary_version(plugin.program_name(), insp.path.as_deref());
        let check = build_plugin_check(&insp, &ver);
        if !check.ok
            && let Some(p) = &check.problem
        {
            problems.push(format!("{}：{p}", check.name));
        }
        plugin_versions.push(ver);
        plugin_checks.push(check);
    }

    let mut host_checks = Vec::new();
    if resolved.plugins.contains(&Plugin::Agent) {
        for insp in hosts::detect_all(ctx.project_dir(), &resolved.dsh_profiles) {
            let hc = build_host_check(&insp, opts.global);
            if !hc.ok
                && let Some(p) = &hc.problem
            {
                problems.push(format!("宿主 {}：{p}", hc.name));
            }
            host_checks.push(hc);
        }
    }

    let versions = summarize_versions(aigit_ver, setup_ver, plugin_versions);
    if !versions.consistent {
        for m in &versions.mismatches {
            problems.push(format!(
                "{} 版本（{}）与预期版本（{}）不一致",
                m.program, m.version, m.expected
            ));
        }
    }

    let ok = center.ok
        && versions.aigit.on_path
        && versions.consistent
        && plugin_checks.iter().all(|p| p.ok)
        && host_checks.iter().all(|h| h.ok);

    Ok(CheckReport {
        ok,
        mode: "check",
        role: resolved.role,
        configured_role: saved.role,
        global: opts.global,
        center,
        plugins: plugin_checks,
        hosts: host_checks,
        versions,
        problems,
    })
}

fn build_plugin_check(insp: &PluginInspection, ver: &ProgramVersion) -> PluginCheck {
    let ok = insp.on_path && insp.registered && !insp.needs_reinstall && !insp.needs_upstream_reset;
    PluginCheck {
        name: insp.plugin.as_str().into(),
        program: insp.program.into(),
        on_path: insp.on_path,
        path: insp.path.as_ref().map(|p| p.display().to_string()),
        registered: insp.registered,
        missing_points: insp.missing_points.clone(),
        version: ver.version.clone(),
        version_status: ver.status,
        ok,
        problem: (!ok).then(|| insp.problem.clone()).flatten(),
        hint: (!ok).then(|| insp.hint.clone()).flatten(),
    }
}

fn build_host_check(insp: &HostInspection, global: bool) -> HostCheck {
    let name = insp.host.as_str().to_string();
    let scope = insp.active_scope(global).map(str::to_string);
    let installed = scope.is_some();
    let (ok, note, problem, hint) = if global {
        if insp.global_installed && !insp.global_disabled {
            (true, insp.note.clone(), None, None)
        } else if insp.global_disabled {
            (
                false,
                None,
                Some("全局插件已安装但处于停用状态".into()),
                Some("运行 aigit setup --global 重新启用".into()),
            )
        } else {
            (
                false,
                None,
                Some("尚未在用户全局安装 hook".into()),
                Some("运行 aigit setup --global 安装".into()),
            )
        }
    } else if insp.host.supports_project() {
        if installed && !insp.project_outdated {
            (true, None, None, None)
        } else if insp.project_outdated {
            (
                false,
                None,
                Some("仓库内宿主插件包与当前版本不一致".into()),
                Some("运行 aigit setup 更新".into()),
            )
        } else {
            (
                false,
                None,
                Some("尚未接入 hook".into()),
                Some("运行 aigit setup 接入".into()),
            )
        }
    } else if insp.global_installed {
        (true, insp.note.clone(), None, None)
    } else {
        (
            true,
            Some("仅支持用户全局安装；如需接入请运行 aigit setup --global".into()),
            None,
            None,
        )
    };
    HostCheck {
        name,
        program: insp.program.display().to_string(),
        package: insp.package.as_ref().map(|p| p.display().to_string()),
        supports_project: insp.host.supports_project(),
        installed,
        scope,
        ok,
        note,
        problem,
        hint,
    }
}

fn probe_aigit_version() -> ProgramVersion {
    let on_path = repo::find_aigit_on_path();
    let query_path = on_path.clone().or_else(|| {
        std::env::var_os("AIGIT_EXE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_file())
    });
    let mut ver = probe_binary_version("aigit", query_path.as_deref());
    ver.on_path = on_path.is_some();
    ver.path = on_path.map(|p| p.display().to_string());
    if !ver.on_path && ver.status == VersionStatus::Missing {
        ver.status = VersionStatus::Missing;
    }
    ver
}

fn own_setup_version() -> ProgramVersion {
    let on_path = platform::find_program(PROGRAM);
    let path = on_path
        .clone()
        .or_else(|| std::env::current_exe().ok())
        .map(|p| p.display().to_string());
    let info = aigit_plugin_kit::version::Info::current(PROGRAM, VERSION);
    ProgramVersion {
        program: PROGRAM.into(),
        on_path: on_path.is_some(),
        path,
        version: Some(info.version.into()),
        commit: Some(info.commit.into()),
        status: VersionStatus::Ok,
    }
}

/// 调用 `<program> --version --json` 解析版本；不支持 JSON 版本输出的程序按“版本未知”返回，不报错。
pub fn probe_binary_version(program: &str, path: Option<&Path>) -> ProgramVersion {
    let Some(bin) = path else {
        return ProgramVersion {
            program: program.into(),
            on_path: false,
            path: None,
            version: None,
            commit: None,
            status: VersionStatus::Missing,
        };
    };
    let mut cmd = Command::new(bin);
    cmd.args(["--version", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for var in git::LOCATION_VARS {
        cmd.env_remove(var);
    }
    for var in aigit::HOOK_ENV_VARS {
        cmd.env_remove(var);
    }
    let parsed = cmd
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_version_json(&o.stdout));
    match parsed {
        Some((version, commit)) => ProgramVersion {
            program: program.into(),
            on_path: true,
            path: Some(bin.display().to_string()),
            version: Some(version),
            commit,
            status: VersionStatus::Ok,
        },
        None => ProgramVersion {
            program: program.into(),
            on_path: true,
            path: Some(bin.display().to_string()),
            version: None,
            commit: None,
            status: VersionStatus::Unknown,
        },
    }
}

/// 从 `--version --json` 的 stdout 提取 `(version, optional_commit)`。
pub fn parse_version_json(stdout: &[u8]) -> Option<(String, Option<String>)> {
    let text = std::str::from_utf8(stdout).ok()?.trim();
    if !text.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(text).ok()?;
    let version = val.get("version")?.as_str()?.trim();
    if version.is_empty() {
        return None;
    }
    let commit = ["commit", "git_sha", "git_commit", "rev"]
        .iter()
        .find_map(|k| val.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((version.to_string(), commit))
}

fn summarize_versions(
    aigit: ProgramVersion,
    setup: ProgramVersion,
    plugins: Vec<ProgramVersion>,
) -> VersionSummary {
    let mut unknown = Vec::new();
    let mut known: Vec<(&str, &str)> = Vec::new();
    for item in std::iter::once(&aigit)
        .chain(std::iter::once(&setup))
        .chain(plugins.iter())
    {
        match (item.status, item.version.as_deref()) {
            (VersionStatus::Ok, Some(v)) => known.push((item.program.as_str(), v)),
            (VersionStatus::Unknown, _) => unknown.push(item.program.clone()),
            _ => {}
        }
    }
    let expected = aigit
        .version
        .clone()
        .or_else(|| known.first().map(|(_, v)| (*v).to_string()));
    let mut mismatches = Vec::new();
    let distinct: BTreeSet<&str> = known.iter().map(|(_, v)| *v).collect();
    if distinct.len() > 1
        && let Some(ref exp) = expected
    {
        for (prog, ver) in &known {
            if *ver != exp.as_str() {
                mismatches.push(VersionMismatch {
                    program: (*prog).into(),
                    version: (*ver).into(),
                    expected: exp.clone(),
                });
            }
        }
    }
    VersionSummary {
        consistent: mismatches.is_empty(),
        expected,
        aigit,
        setup,
        plugins,
        mismatches,
        unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_version_json_and_treats_plain_text_as_unknown() {
        assert_eq!(
            parse_version_json(br#"{"ok":true,"name":"aigit","version":"0.2.0"}"#),
            Some(("0.2.0".into(), None))
        );
        assert_eq!(
            parse_version_json(br#"{"version":"0.2.0","commit":"abc1234"}"#),
            Some(("0.2.0".into(), Some("abc1234".into())))
        );
        assert_eq!(parse_version_json(b"aigit 0.1.0\n"), None);
        assert_eq!(parse_version_json(b""), None);
    }

    #[test]
    fn summarize_versions_ignores_unknown_and_flags_mismatch() {
        let mk = |prog: &str, ver: Option<&str>, status| ProgramVersion {
            program: prog.into(),
            on_path: true,
            path: Some(format!("/bin/{prog}")),
            version: ver.map(str::to_string),
            commit: None,
            status,
        };
        let ok_sum = summarize_versions(
            mk("aigit", None, VersionStatus::Unknown),
            mk("aigit-setup", Some("0.1.0"), VersionStatus::Ok),
            vec![mk("aigit-test", None, VersionStatus::Unknown)],
        );
        assert!(ok_sum.consistent);
        assert_eq!(ok_sum.unknown, vec!["aigit", "aigit-test"]);

        let bad_sum = summarize_versions(
            mk("aigit", Some("0.2.0"), VersionStatus::Ok),
            mk("aigit-setup", Some("0.1.0"), VersionStatus::Ok),
            vec![mk("aigit-test", Some("0.2.0"), VersionStatus::Ok)],
        );
        assert!(!bad_sum.consistent);
        assert_eq!(bad_sum.mismatches.len(), 1);
        assert_eq!(bad_sum.mismatches[0].program, "aigit-setup");
    }
}
