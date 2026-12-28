//! Build and render `aigit test status [--json]`.

use crate::Result;
use crate::config::Config;
use crate::coverage;
use crate::engine::describe_problem;
use crate::git::{Repo, short_id};
use crate::notify::{GONE_TELL_PREFIX, failure_key};
use crate::state::{RunningInfo, StateDb, is_worker_locked};
use aigit_plugin_kit::aigit::RegistrationReport;
use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize)]
pub struct UntestedInfo {
    pub count: usize,
    pub commits: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CulpritInfo {
    pub commit: String,
    pub change: Option<String>,
    pub dir: Option<String>,
    pub external: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FailureInfo {
    pub block: String,
    pub state: String,
    pub since_commit: Option<String>,
    pub last_good_commit: Option<String>,
    pub culprit: Option<CulpritInfo>,
    pub subsequent_failures: u32,
    pub timed_out: bool,
    pub output_tail: String,
    pub updated_at: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_tests: Vec<String>,
    /// Not confirmed on the last tested main (its recheck timed out, or a
    /// suite-only round left it alone): the next `part` round checks it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unverified: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct HeldInfo {
    pub dir: Option<String>,
    pub key: String,
    pub todo: bool,
    pub paths: Vec<String>,
    pub text: String,
    pub reason: String,
    pub since: i64,
    pub block: String,
    pub commit: Option<String>,
    pub change: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Notification {
    pub dir: String,
    pub main: String,
    pub key: String,
    pub block: String,
    pub culprit_commit: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AlarmInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    pub kind: String,
    pub text: String,
    pub since: i64,
    pub block: String,
    pub subsequent_failures: u32,
    pub culprit_commit: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gone_tests: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped_tests: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub added_tests: Vec<String>,
    /// `uncovered`: the files, each with where it was found
    /// (`read`, `graph` or `read+graph`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<UncoveredFile>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UncoveredFile {
    pub path: String,
    pub source: String,
    pub since: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fast: Option<crate::fast::Snapshot>,
    pub ok: bool,
    pub configured: bool,
    pub installed: bool,
    pub registration: RegistrationReport,
    pub mode: String,
    pub main: Option<String>,
    pub last_tested: Option<String>,
    pub last_passed: Option<String>,
    pub running: Option<RunningInfo>,
    pub untested: UntestedInfo,
    pub failures: Vec<FailureInfo>,
    pub held: Vec<HeldInfo>,
    pub alarms: Vec<AlarmInfo>,
    pub notifications: Vec<Notification>,
    pub notice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared: Option<crate::shared::SharedStatus>,
}

/// Collect live repository, config, lock, and state information into a `StatusReport`.
pub fn collect(repo: &Repo) -> Result<StatusReport> {
    let config = Config::load(repo)?;
    let configured = config.is_configured();
    let main = repo.main_commit()?;
    let mut db = StateDb::open_if_exists(&crate::shared::db_dir(repo, &config))?;
    let shared = crate::shared::status(db.as_ref(), &config, main.as_deref())?;
    if config.receives() && shared.as_ref().is_some_and(|s| s.state != "settled") {
        db = None;
    }
    let meta = |key| db.as_ref().map(|db| db.get_meta(key)).transpose();
    let (last_tested, last_passed) = (
        meta("last_tested")?.flatten(),
        meta("last_passed")?.flatten(),
    );

    // Locked before the worker has said what it runs: it is starting.
    let running = if is_worker_locked(&repo.state_dir)? {
        let said = db.as_ref().map(StateDb::get_running).transpose()?.flatten();
        said.or_else(|| {
            Some(RunningInfo {
                pid: 0,
                commit: main.clone().unwrap_or_default(),
                phase: "starting".to_string(),
                block: String::new(),
                started_at: crate::now(),
                target_commit: None,
                child_pgid: None,
            })
        })
    } else {
        None
    };

    // Not yet tested: what came after the main commit currently under test
    // (NOT a historical bisect/confirm probe commit), or else the commit
    // tested last (including while the worker is still starting up).
    let mut untested = UntestedInfo::default();
    if configured && let Some(main) = &main {
        let anchor = match running.as_ref() {
            Some(r) if r.phase == "starting" => last_tested.as_deref(),
            Some(r) => r
                .target_commit
                .as_deref()
                .filter(|c| !c.is_empty())
                .or_else(|| (r.phase == "testing").then_some(r.commit.as_str()))
                .or(last_tested.as_deref()),
            None => last_tested.as_deref(),
        };
        untested.commits = match anchor {
            Some(from) => repo.first_parent_chain(from, main)?,
            None => None,
        }
        .unwrap_or_else(|| vec![main.clone()]);
        untested.count = untested.commits.len();
    }

    let mut notifications = Vec::new();
    let (failures, held, alarms) = collect_state_items(db.as_ref(), &config, &mut notifications)?;

    let notice = if !configured && config.fast_commands.is_empty() {
        Some("没有配测试命令".to_string())
    } else if main.is_none() {
        Some("主干 refs/aigit/main 尚未初始化".to_string())
    } else {
        None
    };

    let registration =
        repo.check_points(crate::NAME, crate::REGISTER_POINTS, "aigit test install")?;
    let fast = crate::fast::snapshot(&repo.state_dir.join("fast"))?;
    Ok(StatusReport {
        fast: (fast.definition == config.fingerprint && !fast.checks.is_empty()).then_some(fast),
        ok: true,
        configured,
        installed: registration.complete,
        registration,
        mode: config.mode.as_str().to_string(),
        main,
        last_tested,
        last_passed,
        running,
        untested,
        failures,
        held,
        alarms,
        notifications,
        notice,
        shared,
    })
}

fn collect_state_items(
    db: Option<&StateDb>,
    config: &Config,
    notifications: &mut Vec<Notification>,
) -> Result<(Vec<FailureInfo>, Vec<HeldInfo>, Vec<AlarmInfo>)> {
    let (mut failures, mut held, mut alarms) = (Vec::new(), Vec::new(), Vec::new());
    let Some(db) = db else {
        return Ok((failures, held, alarms));
    };
    collect_block_items(
        db,
        config,
        notifications,
        &mut failures,
        &mut held,
        &mut alarms,
    )?;
    for (key, rec) in db.list_not_run()? {
        if !config.has_unit_key(&key) {
            continue;
        }
        let reason = crate::notify::short_not_run_reason(&rec.reason);
        alarms.push(AlarmInfo {
            dir: None,
            kind: "not_run".to_string(),
            text: format!(
                "块 {} 的测试命令没跑起来（{}）：{}。若缺少工具，请用 git config --add aigit-test.env PATH=<工具目录>:$PATH 补齐 PATH",
                rec.block, rec.command, reason
            ),
            since: rec.since,
            block: rec.block,
            subsequent_failures: 0,
            culprit_commit: None,
            gone_tests: Vec::new(),
            skipped_tests: Vec::new(),
            added_tests: Vec::new(),
            files: Vec::new(),
        });
    }
    alarms.extend(uncovered_alarms(db, config)?);
    collect_gone_items(db, config, &mut held, &mut alarms)?;
    Ok((failures, held, alarms))
}

fn collect_block_items(
    db: &StateDb,
    config: &Config,
    notifications: &mut Vec<Notification>,
    failures: &mut Vec<FailureInfo>,
    held: &mut Vec<HeldInfo>,
    alarms: &mut Vec<AlarmInfo>,
) -> Result<()> {
    let unverified = crate::evidence::unverified(db)?;
    for b in db.list_blocks()? {
        if !config.has_unit_key(&b.block_key) {
            continue;
        }
        if !unverified.contains(&b.block_key)
            && let Some(culprit_commit) = &b.culprit_commit
            && let Some((dir, key)) = crate::deliver::target(&b)
            && let Some(main) = db.get_meta(&key)?
            && std::path::Path::new(&dir).is_dir()
        {
            notifications.push(Notification {
                dir,
                key,
                main,
                block: b.display_name.clone(),
                culprit_commit: culprit_commit.clone(),
            });
        }
        if b.is_problem() {
            let culprit = b.culprit_commit.as_ref().map(|c| CulpritInfo {
                commit: c.clone(),
                change: b.culprit_change.clone(),
                dir: b.culprit_dir.clone(),
                external: b.culprit_external,
            });
            failures.push(FailureInfo {
                block: b.display_name.clone(),
                state: b.state.clone(),
                since_commit: b.first_failed_commit.clone(),
                last_good_commit: b.last_good_commit.clone(),
                culprit,
                subsequent_failures: b.subsequent_failures,
                timed_out: b.timed_out,
                output_tail: b.output_tail.clone(),
                updated_at: b.updated_at,
                failed_tests: b.failed_tests.clone(),
                unverified: unverified.contains(&b.block_key),
            });
        }
        if let Some(text) = b.held_text {
            held.push(HeldInfo {
                dir: b.culprit_dir.clone(),
                key: failure_key(
                    &b.block_key,
                    b.culprit_commit.as_deref().unwrap_or_default(),
                ),
                todo: true,
                paths: b.held_paths,
                text,
                reason: b
                    .held_reason
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
                since: b.held_since.unwrap_or(b.updated_at),
                block: b.display_name.clone(),
                commit: b.culprit_commit.clone(),
                change: b.culprit_change.clone(),
            });
        }
        if let Some(text) = b.alarm_text {
            alarms.push(AlarmInfo {
                dir: alarm_dir(b.told_dir, b.culprit_dir, b.held_reason.as_deref()),
                kind: "failing".to_string(),
                text,
                since: b.alarm_since.unwrap_or(b.updated_at),
                block: b.display_name.clone(),
                subsequent_failures: b.subsequent_failures,
                culprit_commit: b.culprit_commit.clone(),
                gone_tests: Vec::new(),
                skipped_tests: Vec::new(),
                added_tests: Vec::new(),
                files: Vec::new(),
            });
        }
        if let Some(err) = b.report_error {
            alarms.push(AlarmInfo {
                dir: None,
                kind: "report_error".to_string(),
                text: format!(
                    "块 {} 的测试报告解析失败：{}（当前按退出码判断）",
                    b.display_name, err
                ),
                since: b.report_error_since.unwrap_or(b.updated_at),
                block: b.display_name,
                subsequent_failures: 0,
                culprit_commit: None,
                gone_tests: Vec::new(),
                skipped_tests: Vec::new(),
                added_tests: Vec::new(),
                files: Vec::new(),
            });
        }
    }
    Ok(())
}

/// A remote path can coincide with a local directory. Only a resolved local
/// destination or an unsuccessful local delivery gives an alarm a local owner.
fn alarm_dir(target: Option<String>, held: Option<String>, reason: Option<&str>) -> Option<String> {
    target
        .or_else(|| {
            held.filter(|_| matches!(reason, Some("tell_failed" | "no_agent" | "no_paths")))
        })
        .filter(|dir| std::path::Path::new(dir).is_dir())
}

fn collect_gone_items(
    db: &StateDb,
    config: &Config,
    held: &mut Vec<HeldInfo>,
    alarms: &mut Vec<AlarmInfo>,
) -> Result<()> {
    let gone_cutoff = crate::now() - i64::from(config.gone_days) * 86400;
    for g in db.list_gone_alarms(gone_cutoff)? {
        if !config.has_unit_key(&g.block_key) {
            continue;
        }
        if let Some(text) = g.held_text {
            held.push(HeldInfo {
                dir: g.held_dir.clone(),
                key: format!("{GONE_TELL_PREFIX}:{}", g.display_name),
                todo: false,
                paths: g.held_paths,
                text,
                reason: g
                    .held_reason
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
                since: g.created_at,
                block: g.display_name.clone(),
                commit: Some(g.commit_sha.clone()),
                change: g.held_change,
            });
        }
        alarms.push(AlarmInfo {
            dir: alarm_dir(g.told_dir, g.held_dir, g.held_reason.as_deref()),
            kind: "tests_gone".to_string(),
            text: g.text,
            since: g.created_at,
            block: g.display_name,
            subsequent_failures: 0,
            culprit_commit: Some(g.commit_sha),
            gone_tests: g.gone_tests,
            skipped_tests: g.skipped_tests,
            added_tests: g.added_tests,
            files: Vec::new(),
        });
    }
    Ok(())
}

/// One `uncovered` alarm per configured block with files it depends on
/// that its configuration does not cover (Step 1 only; suppressed when `autoBlocks` is on).
fn uncovered_alarms(db: &StateDb, config: &Config) -> Result<Vec<AlarmInfo>> {
    if config.auto_blocks {
        return Ok(Vec::new());
    }
    let mut alarms = Vec::new();
    for block in config.blocks.values() {
        let files = coverage::alarm_files(db, config, block)?;
        let Some(since) = files.iter().map(|u| u.since).min() else {
            continue;
        };
        alarms.push(AlarmInfo {
            dir: None,
            kind: "uncovered".to_string(),
            text: coverage::alarm_text(&block.name, &files),
            since,
            block: block.name.clone(),
            subsequent_failures: 0,
            culprit_commit: None,
            gone_tests: Vec::new(),
            skipped_tests: Vec::new(),
            added_tests: Vec::new(),
            files: files
                .into_iter()
                .map(|u| UncoveredFile {
                    path: u.path,
                    source: u.source,
                    since: u.since,
                })
                .collect(),
        });
    }
    Ok(alarms)
}

/// Render human-readable Chinese status text.
pub fn render_text(s: &StatusReport) -> String {
    let mut lines = vec![format!(
        "aigit-test（模式：{}，{}）",
        s.mode,
        s.registration.format_status()
    )];
    if let Some(fast) = &s.fast {
        for check in &fast.checks {
            let result = if check.passed { "通过" } else { "失败" };
            let mut line = format!(
                "快速编译 {} {}：{result}",
                short_id(&fast.main),
                check.block
            );
            if let Some(dir) = &check.dir {
                line.push_str(&format!("，负责目录 {dir}"));
            }
            lines.push(line);
        }
    }
    if let Some(shared) = &s.shared {
        let state = match shared.state.as_str() {
            "settled" => "已复用本次主干结论",
            "publishing" => "本机运行并发布结论",
            "different_suite" => "测试定义不同，等待匹配的结论",
            "different_environment" => "测试环境不同，等待匹配的结论",
            "unverified" => "运行机尚未测出结论",
            _ => "等待当前主干的测试结论",
        };
        lines.push(format!(
            "运行机 {}（{}）  {state}",
            shared.runner, shared.environment
        ));
    }
    if let Some(notice) = &s.notice {
        lines.push(format!("提示：{notice}"));
    }
    let short = |v: &Option<String>| v.as_deref().map_or("无", short_id).to_string();
    lines.push(format!(
        "主干：{}  上次测过：{}  上次通过：{}",
        short(&s.main),
        short(&s.last_tested),
        short(&s.last_passed)
    ));
    lines.push(match &s.running {
        Some(r) => format!(
            "正在运行：{} 块 {}（提交 {}，pid {}）",
            r.phase,
            r.block,
            short_id(&r.commit),
            r.pid
        ),
        None => "正在运行：无".to_string(),
    });
    let mut untested = format!("攒着没测的落地：{}", s.untested.count);
    if s.untested.count > 0 {
        let preview: Vec<&str> = s
            .untested
            .commits
            .iter()
            .take(5)
            .map(|c| short_id(c))
            .collect();
        untested.push_str(&format!("（{}）", preview.join(", ")));
    }
    lines.push(untested);

    if !s.failures.is_empty() {
        lines.push("已知的失败：".to_string());
    }
    for f in &s.failures {
        let culprit = f.culprit.as_ref();
        let commit = culprit.map(|c| c.commit.as_str());
        let mut row = format!(
            "  - {}",
            describe_problem(&f.block, &f.state, f.timed_out, commit)
        );
        if let Some(ch) = culprit.and_then(|c| c.change.as_deref()) {
            row.push_str(&format!("，改动 {}", short_id(ch)));
        }
        if let Some(dir) = culprit.and_then(|c| c.dir.as_deref()) {
            row.push_str(&format!("，目录 {dir}"));
        }
        if f.subsequent_failures > 0 {
            row.push_str(&format!("，之后又测了 {} 次仍失败", f.subsequent_failures));
        }
        if f.unverified {
            row.push_str("，待复核（没在最近测的主干上确认，下一轮 part 测试会再核实）");
        }
        if !f.failed_tests.is_empty() {
            let preview: Vec<&str> = f.failed_tests.iter().take(5).map(String::as_str).collect();
            let extra = if f.failed_tests.len() > 5 {
                format!(" 等 {} 个", f.failed_tests.len())
            } else {
                String::new()
            };
            row.push_str(&format!("，失败测试：{}{extra}", preview.join(", ")));
        }
        lines.push(row);
    }
    if !s.held.is_empty() {
        lines.push("还没交到 agent 手里的话：".to_string());
    }
    for m in &s.held {
        lines.push(format!("  - [{} / {}] {}", m.block, m.reason, m.text));
    }
    if !s.alarms.is_empty() {
        lines.push("警报：".to_string());
    }
    for a in &s.alarms {
        lines.push(format!("  - {}", a.text));
    }
    lines.join("\n")
}
