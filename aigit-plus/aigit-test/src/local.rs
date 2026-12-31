//! Foreground tests of the current worktree. Only completed runs publish a
//! worktree-specific receipt for aigit-agent, separate from trunk results.

mod selection;
pub(crate) mod workspace;

use crate::config::{Config, TestUnit};
use crate::git::{Repo, short_id};
use crate::launch::{self, End, Request};
use crate::packages::{self, Scope};
use crate::{Result, platform};
use aigit_plugin_kit::{fsutil, note, test_env};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize)]
pub struct Report {
    ok: bool,
    plan: bool,
    workdir: PathBuf,
    base: String,
    landing: Option<String>,
    paths: Vec<String>,
    reason: Option<Reason>,
    units: Vec<Unit>,
    /// Set when blocks could not narrow it down and packages could.
    packages: Option<Scope>,
    executed: bool,
    passed: Option<bool>,
    run_id: Option<String>,
}

#[derive(Serialize)]
struct Unit {
    block: String,
    cmd: String,
    passed: Option<bool>,
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<aigit_diagnostics_kit::build::System>,
}

impl From<TestUnit> for Unit {
    fn from(value: TestUnit) -> Self {
        Self {
            block: value.name,
            cmd: value.cmd,
            passed: None,
            exit_code: None,
            system: None,
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    NoChanges,
    NoBlocks,
    Global,
    InsufficientDependencies,
    UnknownDependency,
    Unmatched,
    Ignored,
    AllBlocks,
    FullSuite,
    OnlyAffected,
}

impl Reason {
    /// Nothing smaller to look for: nothing to test, or everything on request.
    fn is_final(self) -> bool {
        matches!(self, Self::NoChanges | Self::Ignored | Self::Global)
    }

    fn explanation(self) -> &'static str {
        match self {
            Self::NoChanges => "本目录没有改动和可供复测的自身落地",
            Self::NoBlocks => "仓库未配置测试块",
            Self::Global => "改动涉及全局文件",
            Self::InsufficientDependencies => "自动分块缺少当前定义的依赖记录",
            Self::UnknownDependency => "依赖图无法确认改动范围",
            Self::Unmatched => "存在未归入测试块的文件",
            Self::Ignored => "改动全部命中忽略规则",
            Self::AllBlocks => "改动涉及全部测试块",
            Self::FullSuite => "选中的命令与整套测试命令相同",
            Self::OnlyAffected => "没有改到任何包，受影响的包加 --affected 才测",
        }
    }
}

impl Report {
    pub fn text(&self) -> String {
        let mut lines = vec![format!("本目录基线 {}", short_id(&self.base))];
        if let Some(commit) = &self.landing {
            lines.push(format!("复测最近的自身落地 {}", short_id(commit)));
        }
        lines.extend(self.paths.iter().map(|path| format!("  {path}")));
        if let Some(reason) = self.reason {
            lines.push(format!(
                "无法缩小测试范围，未执行测试。{}",
                reason.explanation()
            ));
        }
        if let Some(scope) = &self.packages {
            if !scope.changed.is_empty() {
                lines.push(format!("改到的包：{}", scope.changed.join("、")));
            }
            if !scope.affected.is_empty() {
                lines.push(format!("还可能受影响的 {} 个包：", scope.affected.len()));
                lines.extend(scope.affected.iter().map(|a| format!("  {}", a.text())));
            }
        }
        for unit in &self.units {
            let state = match unit.passed {
                None => "计划",
                Some(true) => "通过",
                Some(false) => "失败",
            };
            lines.push(format!("{state} {}  {}", unit.block, unit.cmd));
        }
        lines.join("\n")
    }

    pub fn exit_code(&self) -> i32 {
        match self.passed {
            None if self.plan => 0,
            Some(true) => 0,
            Some(false) => 1,
            None => 2,
        }
    }
}

/// Blocks say nothing smaller than everything. Packages often do.
fn by_package(
    config: &Config,
    view: &workspace::Changes,
    affected: bool,
    reason: Reason,
) -> Result<(Vec<Unit>, Option<Reason>, Option<Scope>)> {
    let scope = match packages::scope(&view.root, &view.paths) {
        Ok(Some(scope)) => scope,
        Ok(None) => return Ok((vec![], Some(reason), None)),
        Err(e) if e.is_code("go_list") => {
            note!(e.code, "没法缩小测试范围，照原样跑：{e}");
            let mut units = vec![package_unit("go-packages", "go test ./...".into())];
            if view.root.join("Cargo.toml").is_file() {
                units.push(package_unit("packages", "cargo test --workspace".into()));
            }
            return Ok((units, None, None));
        }
        Err(e) => return Err(e),
    };
    let mut names: Vec<&str> = scope.changed.iter().map(String::as_str).collect();
    names.extend(
        scope
            .affected
            .iter()
            .filter(|a| {
                affected
                    || scope.runners.contains(&a.package)
                    || (scope.go.contains(&a.package) && a.why == packages::Why::Workspace)
            })
            .map(|a| a.package.as_str()),
    );
    if names.is_empty() {
        let reason = if scope.affected.is_empty() {
            Reason::Ignored
        } else {
            Reason::OnlyAffected
        };
        return Ok((vec![], Some(reason), Some(scope)));
    }
    let (go, cargo): (Vec<_>, Vec<_>) =
        names.into_iter().partition(|name| scope.go.contains(*name));
    let mut units = Vec::new();
    if !go.is_empty() {
        units.push(package_unit(
            "go-packages",
            format!("go test {}", go.join(" ")),
        ));
    }
    if !cargo.is_empty() {
        let selected: Vec<String> = cargo.iter().map(|name| format!("-p {name}")).collect();
        let cmd = config
            .packages_cmd
            .replace("{packages}", &selected.join(" "));
        units.push(package_unit("packages", cmd));
    }
    Ok((units, None, Some(scope)))
}

fn package_unit(block: &str, cmd: String) -> Unit {
    Unit {
        block: block.into(),
        cmd,
        passed: None,
        exit_code: None,
        system: None,
    }
}

pub fn run(start: &Path, plan: bool, affected: bool, json: bool) -> Result<Report> {
    let repo = Repo::discover(start)?;
    let config = Config::load(&repo)?;
    let view = workspace::Changes::load(&repo, start)?;
    let (units, reason, packages) = match selection::choose(&repo, &config, &view)? {
        Ok(selected) => (selected.into_iter().map(Unit::from).collect(), None, None),
        Err(reason) if reason.is_final() => (vec![], Some(reason), None),
        Err(reason) => by_package(&config, &view, affected, reason)?,
    };
    let mut report = Report {
        ok: true,
        plan,
        workdir: view.root,
        base: view.base,
        landing: view.landing,
        paths: view.paths,
        reason,
        units,
        packages,
        executed: false,
        passed: None,
        run_id: None,
    };
    if plan || report.units.is_empty() {
        return Ok(report);
    }
    let single = report.units.len() == 1;
    // 几条都按开始的时刻和同一个会话排，不必在外面再包一层。
    let request = Request {
        source: "local",
        agent: launch::agent(start),
        submitted_at_ms: Some(crate::now_ms()),
        ..Request::default()
    };
    for unit in &mut report.units {
        if single && unit.cmd.starts_with("cargo ") && unit.cmd.contains("--message-format") {
            unit.system = Some(aigit_diagnostics_kit::build::system(
                &report.workdir,
                &config.env,
                &unit.cmd,
            ));
        }
        let mut cmd = platform::shell_command(&unit.cmd);
        cmd.current_dir(&report.workdir)
            .envs(config.env.iter().map(|(k, v)| (k, v)))
            .env("AIGIT_TEST_JOBS", config.jobs.to_string())
            .env("AIGIT_TEST_BLOCK", &unit.block);
        test_env::isolate_test_env(&mut cmd);
        let output = |run: &mut Command| {
            if json {
                run.stdout(std::io::stderr());
            }
            Ok(())
        };
        let ended = request.run(&cmd, &launch::environment(&cmd), output, |_| Ok(()))?;
        let code = match ended.end {
            End::Exited { code, .. } => code,
            End::Interrupted(signal) => {
                return crate::err("interrupted", format!("测试收到中断信号 {signal}"));
            }
            End::Timeout => unreachable!("local commands have no deadline"),
        };
        unit.passed = Some(code == 0);
        unit.exit_code = Some(code);
    }
    report.executed = true;
    report.passed = Some(report.units.iter().all(|unit| unit.passed == Some(true)));
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    report.run_id = Some(format!("{}-{}", std::process::id(), at.as_nanos()));
    fsutil::write_private_atomic(
        &view.git_dir.join("aigit-test-local.json"),
        &serde_json::to_vec(&report)?,
        false,
        false,
    )?;
    Ok(report)
}
