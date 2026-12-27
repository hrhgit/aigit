use crate::POINTS;
use crate::experiments::{Experiment, Version};
use crate::repo::Repo;
use crate::{Failure, Result};
use aigit_plugin_kit::{Error, Global, center};
use serde_json::json;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn uninstall(repo: &Repo) -> Result<()> {
    let active: Vec<_> = Experiment::read(repo)?
        .into_iter()
        .filter(Experiment::active)
        .map(|e| format!("{}  {}", e.id, e.first().meta.dir))
        .collect();
    if !active.is_empty() {
        return Err(Failure::paths(
            "experiment_active",
            "仍有进行中的实验",
            active,
        ));
    }
    Ok(())
}

pub fn run(repo: &Repo, global: &Global) -> Result<()> {
    let installed = repo.git.has_all_points(POINTS, "line")?;
    let experiments = Experiment::read(repo)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| Error::new("time", e.to_string()))?
        .as_secs() as i64;
    let mut alarms = Vec::new();
    let mut active = Vec::new();
    let mut text = Vec::new();
    for exp in experiments.iter().filter(|exp| exp.active()) {
        let first = exp.first();
        let latest = exp.last();
        let dir = Path::new(&first.meta.dir);
        let key = exp.hold();
        let held = dir.is_dir()
            && center::command_json(dir, &["hold", "--list"])?["holds"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|h| h["key"] == key);
        let stale = now.saturating_sub(latest.time) >= 3 * 24 * 60 * 60;
        active.push(json!({"kind":"experiment_active", "id":exp.id, "dir":dir, "latest":latest.number, "held":held, "stale":stale}));
        text.push(format!(
            "{} 进行中  {}  第 {} 版",
            exp.id,
            dir.display(),
            latest.number
        ));
        if !held && warn_once(repo, exp, first, "warn-missing")? {
            let message = format!(
                "实验 {} 的占位已消失。用 aigit hold {key} --for 31536000 继续，或用 aigit line try end --none 结束",
                exp.id
            );
            alarms.push(
                json!({"kind":"experiment_hold_missing", "dir":dir, "text":message, "since":now}),
            );
            text.push(message);
        }
        if stale && warn_once(repo, exp, latest, "warn-stale")? {
            let message = format!(
                "实验 {} 已 3 天没有新版本。用 aigit line try save 继续，或用 aigit line try end <版号> 选择一版，或用 aigit line try end --none 放弃",
                exp.id
            );
            alarms.push(json!({"kind":"experiment_stale", "dir":dir, "text":message, "since":latest.time + 3 * 24 * 60 * 60}));
            text.push(message);
        }
    }
    if text.is_empty() {
        text.push("没有进行中的实验".into());
    }
    global.say(
        json!({"ok":true, "installed":installed, "alarms":alarms, "notifications":active}),
        text.join("\n"),
    );
    Ok(())
}

fn warn_once(repo: &Repo, exp: &Experiment, version: &Version, kind: &str) -> Result<bool> {
    let old = exp.warned.get(kind);
    if old == Some(&version.commit) {
        return Ok(false);
    }
    let absent = "0".repeat(version.commit.len());
    let reference = exp.reference(kind);
    let out = repo.git.run(&[
        "update-ref",
        &reference,
        &version.commit,
        old.unwrap_or(&absent),
    ])?;
    if out.code == 0 {
        return Ok(true);
    }
    if repo.git.read_ref(&reference)?.as_ref() == Some(&version.commit) {
        return Ok(false);
    }
    out.checked(|| "记录实验警报".into())?;
    Ok(false)
}
