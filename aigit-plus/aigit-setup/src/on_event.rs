//! `aigit-setup on-event` 与 `aigit-setup status`：监听 `dir_connected` 事件，
//! 自动给新建工作目录装上项目级宿主 hook；失败按 `on-event` 规矩报出并记入警报进 `aigit status`。

use crate::config::{self, Plugin, SavedConfig};
use crate::exclude;
use crate::ext_hosts_steps;
use crate::generated;
use crate::hosts;
use crate::owned_step;
use crate::plan::{Action, PlannedStep};
use crate::program::{self, ProgramResolution};
use crate::repo::RepoContext;
use crate::steps::{StepRecord, StepStatus};
use crate::{NAME, Result, err, platform};
use aigit_plugin_kit::aigit::{self, Point};
use aigit_plugin_kit::git::Git;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// `aigit-setup` 自身在 aigit 里登记的钩子点清单（登记、撤销、检查、预览与 `--help` 共用）。
pub const REGISTER_POINTS: &[Point] = &[Point::OnEvent, Point::Status];

const ALARMS_DIR: &str = "setup";
const ALARMS_FILE: &str = "alarms.json";
const ALARM_KIND: &str = "host_hook_failed";

/// 给人看的登记命令预览串（如 `"aigit plugin add setup --on-event --status"`）。
pub fn register_command(on: bool) -> String {
    let verb = if on { "add" } else { "remove" };
    format!(
        "aigit plugin {verb} {NAME} {}",
        aigit::format_point_flags(REGISTER_POINTS)
    )
}

/// 给人看的登记键清单（如 `"aigit.onEvent 和 aigit.status"`）。
pub fn register_keys_text() -> String {
    aigit::format_point_keys(REGISTER_POINTS)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredAlarm {
    kind: String,
    dir: String,
    host: String,
    text: String,
    since: i64,
}

fn alarms_path(data_dir: &Path) -> PathBuf {
    data_dir.join(ALARMS_DIR).join(ALARMS_FILE)
}

/// `aigit-setup` 自身钩子点与实际程序路径 的完整核对结果。
#[derive(Debug, Clone)]
pub struct SelfRegistration {
    pub points: aigit::RegistrationReport,
    pub program: ProgramResolution,
}

impl SelfRegistration {
    /// 钩子点完整且分派路径指向有效目标（或合法自定义覆盖）。
    pub fn ok(&self) -> bool {
        self.points.complete && self.program.is_healthy_binding()
    }

    /// 是否因用户自定义/仓库外 `aigit.setup.program` 指向不存在的文件而阻塞。
    pub fn blocked(&self) -> bool {
        self.program.is_blocked_custom()
    }

    /// 不健康时的原因与修复提示。
    pub fn problem_and_hint(&self) -> Option<(String, String)> {
        if self.blocked() {
            return self.program.problem_and_hint();
        }
        if !self.points.complete {
            let detail = if !self.points.missing.is_empty() {
                format!("缺少 {}", self.points.missing.join("、"))
            } else {
                register_keys_text()
            };
            return Some((
                format!("aigit-setup 未完整登记（{detail}；新建工作目录不会自动接入宿主 hook）"),
                "运行 aigit setup 自动登记".into(),
            ));
        }
        self.program.problem_and_hint()
    }
}

/// `aigit-setup` 的登记核对结果（钩子点）。
pub fn check_registration(git: &Git) -> Result<aigit::RegistrationReport> {
    git.check_points(NAME, REGISTER_POINTS, "aigit setup")
}

/// 同时核对 `aigit-setup` 的钩子点与实际程序路径（供规划与 `--check` 共用）。
pub fn inspect_registration(git: &Git) -> Result<SelfRegistration> {
    Ok(SelfRegistration {
        points: check_registration(git)?,
        program: program::resolve(Some(git), NAME)?,
    })
}

/// `aigit-setup` 是否已完整登记在 `REGISTER_POINTS` 清单上。
pub fn is_registered(git: &Git) -> Result<bool> {
    Ok(inspect_registration(git)?.ok())
}

/// `aigit-setup` 是否在 `REGISTER_POINTS` 清单的任一钩子点上有登记（供 `--remove` 判断）。
pub fn is_registered_any(git: &Git) -> Result<bool> {
    git.has_any_point(REGISTER_POINTS, NAME)
}

/// 构造 `setup:on-event` 规划步骤（核对钩子点与实际程序路径）。
pub(crate) fn make_dir_hook_step(ctx: &RepoContext) -> Result<PlannedStep> {
    let cmd = register_command(true);
    let insp = ctx.git.as_ref().map(inspect_registration).transpose()?;
    if insp.as_ref().is_some_and(SelfRegistration::ok) {
        let rec = StepRecord::simple(
            "setup:on-event",
            "setup_hook",
            "setup",
            StepStatus::Skip,
            cmd,
        )
        .with_note(Some("已登记，跳过".into()));
        return Ok(PlannedStep {
            record: rec,
            action: None,
            disclose_global: false,
        });
    }
    let blocked = insp.as_ref().is_some_and(SelfRegistration::blocked);
    let (err_code, msg, hint) = if blocked {
        let (m, h) = insp
            .as_ref()
            .and_then(SelfRegistration::problem_and_hint)
            .unwrap_or_else(|| {
                (
                    "自定义 aigit.setup.program 指向的程序已不存在".into(),
                    String::new(),
                )
            });
        (Some("config".into()), Some(m), (!h.is_empty()).then_some(h))
    } else {
        (None, None, None)
    };
    let note = (!blocked).then(|| {
        insp.as_ref()
            .and_then(|r| r.program.refresh_note())
            .unwrap_or_else(|| "监听 dir_connected，新工作目录自动接入项目级宿主 hook".into())
    });
    let rec = StepRecord::simple(
        "setup:on-event",
        "setup_hook",
        "setup",
        if blocked {
            StepStatus::Blocked
        } else {
            StepStatus::Planned
        },
        cmd,
    )
    .with_affects(vec![".git/config".into()])
    .with_note(note)
    .with_error(err_code, msg, hint);
    Ok(PlannedStep {
        record: rec,
        action: Some(Action::RegisterDirHook),
        disclose_global: false,
    })
}

/// 按 `REGISTER_POINTS` 登记 `setup`，以便新建工作目录自动接入宿主 hook 并上报警报。
pub fn register(ctx: &RepoContext) -> Result<bool> {
    let res = program::resolve(ctx.git.as_ref(), NAME)?;
    let changed = res.register(ctx.aigit_cwd(), REGISTER_POINTS)?;
    Ok(changed)
}

/// 按 `REGISTER_POINTS` 撤掉 `setup`，并清理残留警报文件。
pub fn unregister(ctx: &RepoContext) -> Result<bool> {
    let res = program::resolve(ctx.git.as_ref(), NAME)?;
    let val = res.unregister(ctx.aigit_cwd(), REGISTER_POINTS)?;
    if let Some(git) = &ctx.git {
        clear_all_alarms(&git.data_dir);
    }
    Ok(val)
}

/// 只读返回 `aigit setup status --json`（符合插件统一约定：`ok`、`installed`、`alarms`、`held`）。
pub fn run_status(start: &Path) -> Result<Value> {
    let git = Git::discover(start, false)?;
    let reg = check_registration(&git)?;
    let alarms: Vec<Value> = load_alarms_readonly(&git.data_dir)
        .into_iter()
        .filter(|a| Path::new(&a.dir).is_dir())
        .map(|a| {
            json!({
                "kind": a.kind,
                "dir": a.dir,
                "host": a.host,
                "text": a.text,
                "since": a.since,
            })
        })
        .collect();
    Ok(json!({
        "ok": true,
        "installed": reg.complete,
        "registration": reg.to_json(),
        "alarms": alarms,
        "held": [],
    }))
}

pub fn render_status_text(val: &Value) -> String {
    let reg = if val["installed"] == true {
        format!("已登记（{}）", register_keys_text())
    } else {
        aigit::format_registration_from_json(&val["registration"])
            .unwrap_or_else(|| "未登记".to_string())
    };
    let mut lines = vec![format!("aigit-setup：{reg}")];
    for a in val["alarms"].as_array().into_iter().flatten() {
        let dir = a["dir"].as_str().unwrap_or("");
        let text = a["text"].as_str().unwrap_or("");
        if dir.is_empty() {
            lines.push(format!("  [警报] {text}"));
        } else {
            lines.push(format!("  [警报] {dir}：{text}"));
        }
    }
    lines.join("\n")
}

/// `aigit-setup on-event`：从标准输入读事件，遇到本机的 `dir_connected` 时按 `aigit-setup.*`
/// 给新目录装项目级宿主 hook；失败写入警报并返回非 0（按 `on-event` 规矩重试且进 `aigit status`）。
pub fn run_on_event(start: &Path) -> Result<()> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let raw_events = parse_dir_connected_events(&input);
    if raw_events.is_empty() {
        return Ok(());
    }
    let git = Git::discover(start, false)?;
    let saved = SavedConfig::load(Some(&git))?;
    let resolved = config::resolve(&saved, None, config::FilterArgs::default())?;
    if !resolved.plugins.contains(&Plugin::Agent) {
        return Ok(());
    }

    let local_machine = local_machine_id(&git);
    let mut dirs: Vec<PathBuf> = Vec::new();
    for (dir_str, machine) in raw_events {
        if let (Some(ev_m), Some(local_m)) = (machine.as_deref(), local_machine.as_deref())
            && !ev_m.is_empty()
            && ev_m != local_m
        {
            continue;
        }
        let path = PathBuf::from(&dir_str);
        if !path.is_dir() {
            clear_dir_alarms(&git.data_dir, &path);
            continue;
        }
        if !dirs
            .iter()
            .any(|existing| platform::same_path(existing, &path))
        {
            dirs.push(path);
        }
    }
    if dirs.is_empty() {
        return Ok(());
    }

    // 和 `aigit setup` 同一份路径计划：块里已有的宿主路径照留，再并上新目录要装或已有的。
    let scan = hosts::scan_all(
        &dirs,
        dirs.first().map(PathBuf::as_path),
        &resolved.dsh_profiles,
        true,
    );
    let mut roots = exclude::current_roots(&git).unwrap_or_default();
    for pat in generated::project_patterns_in_scan(&scan) {
        if !roots.iter().any(|r| generated::same_pattern(r, &pat)) {
            roots.push(pat);
        }
    }
    let all_dirs: Vec<PathBuf> = git
        .worktrees()
        .map(|list| list.into_iter().map(|w| w.path).collect())
        .unwrap_or_else(|_| dirs.clone());
    generated::add_hosts_on_disk(&mut roots, &all_dirs);
    if let Err(e) = exclude::apply(&git, Some(&dirs[0]), &roots) {
        let msg = format!("写入 info/exclude 失败：{}", e.message);
        record_alarm(&git.data_dir, &dirs[0], "exclude", msg.clone());
        return err("exclude", msg);
    }
    clear_alarm(&git.data_dir, &dirs[0], "exclude");

    let mut failures = Vec::new();
    // 撤回旧版 setup 记在 aigit-setup.generated 里的可证明旧条目；不再向 aigit.generated 自动添加。
    match generated::managed_patterns(&git).and_then(|managed| {
        if managed.is_empty() {
            Ok(false)
        } else {
            generated::remove(&git)
        }
    }) {
        Ok(_) => clear_alarm(&git.data_dir, &dirs[0], "generated"),
        Err(e) => {
            let msg = format!("撤回旧版 aigit.generated 失败：{}", e.message);
            record_alarm(&git.data_dir, &dirs[0], "generated", msg.clone());
            failures.push(msg);
        }
    }

    apply_hosts_to_dirs(&git.data_dir, &dirs, &scan, &mut failures);

    if let Err(e) = owned_step::run(&dirs) {
        let msg = format!("记生成物清单失败：{}", e.message);
        record_alarm(&git.data_dir, &dirs[0], "owned", msg.clone());
        failures.push(msg);
    } else {
        clear_alarm(&git.data_dir, &dirs[0], "owned");
    }

    connect_extra_hosts(&git, &dirs, &mut failures)?;

    if !failures.is_empty() {
        return err("host_hook_failed", failures.join("；"));
    }
    Ok(())
}

fn apply_hosts_to_dirs(
    data_dir: &Path,
    dirs: &[PathBuf],
    scan: &[hosts::HostReport],
    failures: &mut Vec<String>,
) {
    for (idx, dir_path) in dirs.iter().enumerate() {
        for report in scan {
            let Some(probed) = &report.probe else {
                continue;
            };
            if !report.host.supports_project() {
                continue;
            }
            let Some(insp) = probed.per_dir.get(idx) else {
                continue;
            };
            let host_name = insp.host.as_str();
            if insp.skip_install(false).is_some() {
                clear_alarm(data_dir, dir_path, host_name);
                continue;
            }
            match hosts::install_host(insp, Some(dir_path), dir_path, false) {
                Ok(_) => clear_alarm(data_dir, dir_path, host_name),
                Err(e) => {
                    let msg = format!("给新工作目录装 {host_name} hook 失败：{}", e.message);
                    record_alarm(data_dir, dir_path, host_name, msg.clone());
                    failures.push(msg);
                }
            }
        }
    }
}

/// 额外宿主：一次批量交给底座，按家记警报（每个新目录一条），成功的清掉。
fn connect_extra_hosts(git: &Git, dirs: &[PathBuf], failures: &mut Vec<String>) -> Result<()> {
    for (id, failed) in ext_hosts_steps::connect_dirs(git, dirs)? {
        let msg = failed.map(|why| format!("给新工作目录接额外宿主 {id} 失败：{why}"));
        for dir in dirs {
            match &msg {
                Some(text) => record_alarm(&git.data_dir, dir, &id, text.clone()),
                None => clear_alarm(&git.data_dir, dir, &id),
            }
        }
        failures.extend(msg);
    }
    Ok(())
}

fn parse_dir_connected_events(input: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for line in input.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if val["kind"].as_str() != Some("dir_connected") {
            continue;
        }
        let Some(dir) = val["data"]["dir"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let machine = val["data"]["machine"].as_str().map(str::to_string);
        out.push((dir.to_string(), machine));
    }
    out
}

fn local_machine_id(git: &Git) -> Option<String> {
    let out = aigit::run(
        &git.common_dir,
        &["request"],
        Some(br#"{"protocol":2,"op":"main"}"#),
    )?;
    if !out.status.success() {
        return None;
    }
    let val: Value = serde_json::from_slice(&out.stdout).ok()?;
    val["machine"].as_str().map(str::to_string)
}

fn load_alarms_readonly(data_dir: &Path) -> Vec<StoredAlarm> {
    let path = alarms_path(data_dir);
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_alarms(data_dir: &Path, alarms: &[StoredAlarm]) {
    let path = alarms_path(data_dir);
    if alarms.is_empty() {
        let _ = fs::remove_file(&path);
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(bytes) = serde_json::to_vec_pretty(alarms) else {
        return;
    };
    let tmp = path.with_file_name(format!("alarms.{}.tmp", std::process::id()));
    if fs::write(&tmp, bytes).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

pub fn record_alarm(data_dir: &Path, dir: &Path, host: &str, text: String) {
    let mut alarms = load_alarms_readonly(data_dir);
    let now = aigit_plugin_kit::now();
    let dir_str = dir.display().to_string();
    if let Some(existing) = alarms
        .iter_mut()
        .find(|a| a.host == host && platform::same_path(Path::new(&a.dir), dir))
    {
        existing.text = text;
        existing.dir = dir_str;
    } else {
        alarms.push(StoredAlarm {
            kind: ALARM_KIND.into(),
            dir: dir_str,
            host: host.into(),
            text,
            since: now,
        });
    }
    save_alarms(data_dir, &alarms);
}

pub fn clear_alarm(data_dir: &Path, dir: &Path, host: &str) {
    let path = alarms_path(data_dir);
    if !path.exists() {
        return;
    }
    let mut alarms = load_alarms_readonly(data_dir);
    let before = alarms.len();
    alarms.retain(|a| !(a.host == host && platform::same_path(Path::new(&a.dir), dir)));
    if alarms.len() != before {
        save_alarms(data_dir, &alarms);
    }
}

pub fn clear_dir_alarms(data_dir: &Path, dir: &Path) {
    let path = alarms_path(data_dir);
    if !path.exists() {
        return;
    }
    let mut alarms = load_alarms_readonly(data_dir);
    let before = alarms.len();
    alarms.retain(|a| !platform::same_path(Path::new(&a.dir), dir));
    if alarms.len() != before {
        save_alarms(data_dir, &alarms);
    }
}

pub fn clear_all_alarms(data_dir: &Path) {
    let _ = fs::remove_file(alarms_path(data_dir));
}
