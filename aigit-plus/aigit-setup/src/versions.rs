//! 聚合程序对齐 aigit，独立插件对齐所选发行清单。

use crate::installed::PackageVersion;
use crate::{PROGRAM, Result, VERSION, platform, program, repo};
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{aigit, git};
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
    #[serde(skip)]
    package_version: Option<PackageVersion>,
}

impl ProgramVersion {
    pub(crate) fn with_package_version(mut self, version: Option<PackageVersion>) -> Self {
        self.package_version = version;
        self
    }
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

pub fn probe_aigit_version() -> ProgramVersion {
    let on_path = repo::find_aigit_on_path();
    let query_path = program::find_runnable_aigit();
    let mut ver = probe_binary_version("aigit", query_path.as_deref());
    ver.on_path = on_path.is_some();
    ver.path = query_path.map(|p| p.display().to_string());
    ver
}

/// 按命令行实际分派规则探测 `aigit-setup` 版本：若显式路径或自动登记指向其他程序或已删路径，
/// 探测该实际分派对象（避免用本进程版本掩盖旧登记）；指向当前进程自身时直接返回自身版本。
pub fn probe_setup_version(git: Option<&Git>, start: &Path) -> Result<ProgramVersion> {
    let res = program::resolve_at(git, crate::NAME, Some(start))?;
    let package = res.effective_package_version();
    let Some(eff) = res.effective else {
        return Ok(probe_binary_version(PROGRAM, None));
    };
    let version = if program::self_exe().is_some_and(|me| platform::same_path(&eff, &me)) {
        own_setup_version_at(platform::find_program(PROGRAM).is_some(), Some(eff))
    } else {
        probe_binary_version(PROGRAM, Some(&eff))
    };
    Ok(version.with_package_version(package))
}

fn own_setup_version_at(on_path: bool, path: Option<PathBuf>) -> ProgramVersion {
    let info = aigit_plugin_kit::version::Info::current(PROGRAM, VERSION);
    ProgramVersion {
        program: PROGRAM.into(),
        on_path,
        path: path.map(|p| p.display().to_string()),
        version: Some(info.version.into()),
        commit: Some(info.commit.into()),
        status: VersionStatus::Ok,
        package_version: None,
    }
}

fn run_version_json(bin: &Path) -> Option<Value> {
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
    let out = cmd.output().ok().filter(|o| o.status.success())?;
    let text = std::str::from_utf8(&out.stdout).ok()?.trim();
    if !text.starts_with('{') {
        return None;
    }
    serde_json::from_str::<Value>(text).ok()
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
            package_version: None,
        };
    };
    let parsed = run_version_json(bin).and_then(|val| parse_version_value(&val));
    match parsed {
        Some((version, commit)) => ProgramVersion {
            program: program.into(),
            on_path: true,
            path: Some(bin.display().to_string()),
            version: Some(version),
            commit,
            status: VersionStatus::Ok,
            package_version: None,
        },
        None => ProgramVersion {
            program: program.into(),
            on_path: true,
            path: Some(bin.display().to_string()),
            version: None,
            commit: None,
            status: VersionStatus::Unknown,
            package_version: None,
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
    parse_version_value(&val)
}

fn parse_version_value(val: &Value) -> Option<(String, Option<String>)> {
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

pub fn summarize_versions(
    aigit: ProgramVersion,
    setup: ProgramVersion,
    plugins: Vec<ProgramVersion>,
) -> VersionSummary {
    let mut unknown = Vec::new();
    let mut known: Vec<(&str, &str, Option<&str>)> = Vec::new();
    let mut mismatches = Vec::new();
    for item in std::iter::once(&aigit)
        .chain(std::iter::once(&setup))
        .chain(plugins.iter())
    {
        if let Some(package) = &item.package_version {
            if let Some(mismatch) = compare_package_version(item, package) {
                mismatches.push(mismatch);
            }
        }
        match (item.status, item.version.as_deref()) {
            (VersionStatus::Ok, Some(v)) if item.package_version.is_none() => {
                known.push((
                    item.program.as_str(),
                    v,
                    usable_commit(item.commit.as_deref()),
                ));
            }
            (VersionStatus::Unknown, _) => unknown.push(item.program.clone()),
            _ => {}
        }
    }
    let expected = aigit
        .version
        .clone()
        .or_else(|| known.first().map(|(_, v, _)| (*v).to_string()));
    let expected_commit = expected.as_deref().and_then(|exp| {
        usable_commit(aigit.commit.as_deref()).or_else(|| {
            known
                .iter()
                .find(|(_, v, _)| *v == exp)
                .and_then(|(_, _, c)| *c)
        })
    });
    if let Some(ref exp) = expected {
        for &(prog, ver, commit) in &known {
            if ver != exp.as_str() {
                mismatches.push(VersionMismatch {
                    program: prog.into(),
                    version: ver.into(),
                    expected: exp.clone(),
                });
            } else if let (Some(exp_c), Some(cur_c)) = (expected_commit, commit)
                && !same_commit(exp_c, cur_c)
            {
                mismatches.push(VersionMismatch {
                    program: prog.into(),
                    version: format!("{ver} ({cur_c})"),
                    expected: format!("{exp} ({exp_c})"),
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

fn compare_package_version(
    item: &ProgramVersion,
    package: &PackageVersion,
) -> Option<VersionMismatch> {
    let version = item.version.as_deref().unwrap_or("未知");
    let actual_commit = usable_commit(item.commit.as_deref());
    let expected_commit = usable_commit(package.commit.as_deref());
    let commits_match = expected_commit
        .is_none_or(|expected| actual_commit.is_some_and(|actual| same_commit(expected, actual)));
    if version == package.version && commits_match {
        return None;
    }
    let display = |version: &str, commit: Option<&str>| match commit {
        Some(commit) => format!("{version} ({commit})"),
        None => version.to_string(),
    };
    Some(VersionMismatch {
        program: item.program.clone(),
        version: display(version, actual_commit),
        expected: display(&package.version, expected_commit),
    })
}

fn usable_commit(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"))
}

fn same_commit(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    let hex_only = |s: &str| s.len() >= 7 && s.bytes().all(|ch| ch.is_ascii_hexdigit());
    if !hex_only(a) || !hex_only(b) {
        return false;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    long[..short.len()].eq_ignore_ascii_case(short)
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
            package_version: None,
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

    #[test]
    fn summarize_versions_flags_commit_mismatch_and_allows_missing_or_prefix_commit() {
        let mk = |prog: &str, commit: Option<&str>| ProgramVersion {
            program: prog.into(),
            on_path: true,
            path: Some(format!("/bin/{prog}")),
            version: Some("0.3.0".into()),
            commit: commit.map(str::to_string),
            status: VersionStatus::Ok,
            package_version: None,
        };
        let mismatch = summarize_versions(
            mk("aigit", Some("6106a12d")),
            mk("aigit-setup", Some("f743b07c")),
            vec![mk("aigit-agent", Some("f743b07c"))],
        );
        assert!(!mismatch.consistent);
        assert_eq!(mismatch.mismatches.len(), 2);

        let ok_prefix_and_none = summarize_versions(
            mk("aigit", Some("6106a12d7")),
            mk("aigit-setup", Some("6106a12d")),
            vec![mk("aigit-agent", None), mk("aigit-test", Some("unknown"))],
        );
        assert!(
            ok_prefix_and_none.consistent,
            "{:?}",
            ok_prefix_and_none.mismatches
        );
    }
}
