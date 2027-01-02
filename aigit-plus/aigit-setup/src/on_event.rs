//! `aigit-setup on-event` 与 `aigit-setup status`：监听 `dir_connected` 事件，
//! 自动给新建工作目录装上项目级宿主 hook；失败按 `on-event` 规矩报出并记入警报进 `aigit status`。

use crate::config::{self, Plugin, SavedConfig};
use crate::exclude;
use crate::ext_hosts_steps;
use crate::generated;
use crate::owned_step;
use crate::plan::{Action, PlannedStep};
use crate::program::{self, ProgramResolution};
use crate::repo::RepoContext;
use crate::settings;
use crate::steps::{StepRecord, StepStatus};
use crate::{NAME, Result, err, platform};
use aigit_plugin_kit::aigit::{self, Point};
use aigit_plugin_kit::daemon;
use aigit_plugin_kit::git::Git;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// `aigit-setup` 自身在 aigit 里登记的钩子点清单（登记、撤销、检查、预览与 `--help` 共用）。
pub const REGISTER_POINTS: &[Point] = &[Point::OnEvent, Point::Status];
const EVENTS: &[&str] = &["dir_connected", "landed", "reverted", "main_advanced"];

const ALARMS_DIR: &str = "setup";
const ALARMS_FILE: &str = "alarms.json";
const ALARM_KIND: &str = "host_hook_failed";

fn registration_flags(on: bool) -> Vec<&'static str> {
    let mut flags: Vec<_> = REGISTER_POINTS.iter().map(|point| point.flag()).collect();
    if on {
        for &event in EVENTS {
            flags.extend(["--events", event]);
        }
    }
    flags
}

/// 预览与执行共用同一份登记参数。
pub fn register_command(on: bool) -> String {
    let verb = if on { "add" } else { "remove" };
    format!(
        "aigit plugin {verb} {NAME} {}",
        registration_flags(on).join(" ")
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
    events_match: bool,
    /// 后台底座会不会定时来核对仓库设置。
    pub daemon: bool,
    /// 接了多机时，各机采用到哪一版互相看得到。
    pub reports: bool,
    pub program: ProgramResolution,
}

impl SelfRegistration {
    /// 钩子点完整且分派路径指向有效目标（或合法自定义覆盖）。
    pub fn ok(&self) -> bool {
        self.points.complete
            && self.events_match
            && self.daemon
            && self.reports
            && self.program.is_healthy_binding()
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
        if !self.events_match {
            return Some((
                "aigit-setup 的事件登记需要更新".into(),
                "运行 aigit setup 更新监听的事件".into(),
            ));
        }
        if !self.reports {
            return Some((
                "aigit-setup 没有登记报出采用情况（别的机器看不到这台用的是哪一版设置）".into(),
                "运行 aigit setup 自动登记".into(),
            ));
        }
        if !self.daemon {
            return Some((
                "aigit-setup 没有登记定时核对（错过的仓库设置不会自动补上）".into(),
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
        events_match: git.config_local_all("aigit.setup.events")? == EVENTS,
        daemon: daemon::is_registered(git, NAME)?,
        reports: settings::machines::is_settled(git)?,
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
pub(crate) fn make_dir_hook_step(ctx: &RepoContext, repair: bool) -> Result<PlannedStep> {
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
    let repairable = repair
        && insp
            .as_ref()
            .is_some_and(|r| r.program.is_repairable_broken_local());
    let blocked = insp.as_ref().is_some_and(SelfRegistration::blocked) && !repairable;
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
    let note = if repairable {
        Some("将清除失效的本地 aigit.setup.program 并重新登记当前安装路径".into())
    } else {
        (!blocked).then(|| {
            insp.as_ref()
                .and_then(|r| r.program.refresh_note())
                .unwrap_or_else(|| "监听 dir_connected，新工作目录自动接入项目级宿主 hook".into())
        })
    };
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
    register_for(ctx, false)
}

/// 同 [`register`]，`repair` 为真时先清除失效的本地标准名 `aigit.setup.program`。
pub fn register_for(ctx: &RepoContext, repair: bool) -> Result<bool> {
    let mut res = program::resolve(ctx.git.as_ref(), NAME)?;
    let mut cleared = false;
    if repair && res.clear_repairable_local(ctx.git.as_ref())? {
        cleared = true;
        res = program::resolve(ctx.git.as_ref(), NAME)?;
    }
    let mut changed = res.set_points(ctx.aigit_cwd(), &registration_flags(true), true)?;
    if let Some(git) = &ctx.git {
        changed |= daemon::register(git, NAME, true)?;
        changed |= settings::machines::register(git, true)?;
        changed |= res.commit_install(Some(git))?;
    }
    Ok(changed || cleared)
}

/// 按 `REGISTER_POINTS` 撤掉 `setup`，并清理残留警报文件。
pub fn unregister(ctx: &RepoContext) -> Result<bool> {
    let res = program::resolve(ctx.git.as_ref(), NAME)?;
    let val = res.set_points(ctx.aigit_cwd(), &registration_flags(false), false)?;
    let mut changed = val;
    if let Some(git) = &ctx.git {
        clear_all_alarms(&git.data_dir);
        changed |= daemon::register(git, NAME, false)?;
        changed |= settings::machines::register(git, false)?;
    }
    Ok(changed)
}

/// 只读返回 `aigit setup status --json`（符合插件统一约定：`ok`、`installed`、`alarms`、`held`）。
pub fn run_status(start: &Path) -> Result<Value> {
    let git = Git::discover(start, false)?;
    let reg = check_registration(&git)?;
    let now = settings::adopt::standing(&git);
    let missing = settings::plugins::missing_text(&now.missing);
    let repo_wide = [
        (
            "settings_refused",
            now.refused.map(|p| (p.text, Some(p.since))),
        ),
        (
            "plugins_failed",
            now.plugins.map(|p| (p.text, Some(p.since))),
        ),
        ("program_missing", missing.map(|text| (text, None))),
    ]
    .into_iter()
    .filter_map(|(kind, said)| said.map(|(text, since)| (kind, text, since)))
    .map(|(kind, text, since)| json!({"kind": kind, "dir": "", "text": text, "since": since}));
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
        .chain(repo_wide)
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
    let Some(raw_events) = connected_dirs(&input) else {
        return Ok(());
    };
    let git = Git::discover(start, false)?;
    // 新目录接入和主干变化时立即核对，本机的配置改动还会由后台定时核对。
    tick(&git, start)?;
    if raw_events.is_empty() {
        return Ok(());
    }
    let saved = SavedConfig::load_repo(&RepoContext::inspect(start)?, None)?;
    let resolved = config::resolve_at(&saved, None, config::FilterArgs::default(), Some(start))?;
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

    // 保留已有的宿主路径，并入盘上已有的生成物。新路径由适配器在写入前保护。
    let all_dirs: Vec<PathBuf> = git
        .worktrees()
        .map(|list| list.into_iter().map(|w| w.path).collect())
        .unwrap_or_else(|_| dirs.clone());
    if let Err(e) = exclude::apply_with_roots(&git, Some(&dirs[0]), |mut roots| {
        generated::add_hosts_on_disk(&mut roots, &all_dirs);
        roots
    }) {
        let msg = format!("写入 info/exclude 失败：{}", e.message);
        record_alarm(&git.data_dir, &dirs[0], "exclude", msg.clone());
        return err("exclude", msg);
    }
    clear_alarm(&git.data_dir, &dirs[0], "exclude");

    let mut failures = Vec::new();

    if let Err(e) = owned_step::run(&dirs, false) {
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

/// 额外宿主：一次批量交给 `aigit-agent`，按家记警报（每个新目录一条），成功的清掉。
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

/// 核对本机用的是不是主干现在的仓库设置。设置写坏了只记警报，等人改好，不重试这个事件。
pub fn tick(git: &Git, start: &Path) -> Result<()> {
    match settings::adopt::refresh(git, start) {
        Err(e) if settings::adopt::problem(git).is_none() => Err(e),
        _ => Ok(()),
    }
}

/// 没有相关事件时跳过整批。只有主干改变时返回空目录列表，照常核对设置。
fn connected_dirs(input: &str) -> Option<Vec<(String, Option<String>)>> {
    let mut dirs = None;
    for line in input.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !val["kind"]
            .as_str()
            .is_some_and(|kind| EVENTS.contains(&kind))
        {
            continue;
        }
        let out = dirs.get_or_insert_with(Vec::new);
        if val["kind"].as_str() != Some("dir_connected") {
            continue;
        }
        let Some(dir) = val["data"]["dir"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let machine = val["data"]["machine"].as_str().map(str::to_string);
        out.push((dir.to_string(), machine));
    }
    dirs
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
