//! `aigit disk status`：严格只读，不扫目录、不建目录、不建锁、不写文件；警报现算。

use crate::config::Config;
use crate::space::{self, FsSnapshot};
use crate::state::{self, CLEAN_FAILED_THRESHOLD, LastRun, State};
use crate::{Repo, Result, format_age, format_bytes, now};
use serde_json::{Value, json};
use std::path::PathBuf;

/// 收集只读状态（JSON 格式）。
pub fn collect(repo: &Repo) -> Result<Value> {
    let (cfg, reg) = Config::load_with_registration(repo)?;
    let st = state::read(&repo.state_path())?;

    let (auto_on, auto_why): (bool, Option<&str>) = if !cfg.auto {
        (false, Some("配置 aigit-disk.auto 已关闭"))
    } else if !reg.has_present("aigit.onEvent") {
        (false, Some("未登记事件（运行 aigit disk install 启用）"))
    } else {
        (true, None)
    };

    let fs_paths: Vec<PathBuf> = match &st {
        Some(s) if !s.filesystems.is_empty() => s
            .filesystems
            .iter()
            .map(|f| PathBuf::from(&f.path))
            .collect(),
        _ => vec![repo.common_dir.clone()],
    };
    let mut free = space::collect_filesystems(&fs_paths, &cfg);
    if free.is_empty() {
        free = space::collect_filesystems(std::slice::from_ref(&repo.common_dir), &cfg);
    }

    let alarms = compute_alarms(&cfg, st.as_ref(), &free);
    let mut project = crate::project::report(
        st.as_ref().and_then(|s| s.project_bytes),
        cfg.max_project_size,
    );
    if let Some(limit) = cfg.max_project_size {
        project["build_remaining"] = json!(crate::budget::available(&repo.state_dir, limit)?);
    }

    let last_json = st.as_ref().and_then(|s| s.last.as_ref()).map(|l| {
        json!({
            "time": l.time,
            "cleaned": l.cleaned,
            "freed": l.freed,
        })
    });
    let caches_json = st.as_ref().filter(|s| s.last.is_some()).map(|s| {
        json!({
            "count": s.caches.count,
            "bytes": s.caches.bytes,
        })
    });
    let free_json: Vec<Value> = free
        .iter()
        .map(|f| {
            json!({
                "path": f.path.to_string_lossy(),
                "total": f.total,
                "free": f.free,
                "tight": f.tight,
            })
        })
        .collect();

    Ok(json!({
        "ok": true,
        "installed": reg.complete,
        "registration": reg.to_json(),
        "auto": {
            "on": auto_on,
            "why": auto_why,
        },
        "project": project,
        "last": last_json,
        "caches": caches_json,
        "free": free_json,
        "alarms": alarms,
        "held": [],
    }))
}

fn compute_alarms(cfg: &Config, st: Option<&State>, free: &[FsSnapshot]) -> Vec<Value> {
    let mut alarms = Vec::new();
    let Some(st) = st else {
        return alarms;
    };

    if let Some(last) = &st.last
        && last.exhausted
    {
        let tight_fs = free.iter().find(|f| f.tight);
        let over_max = cfg.max_size.filter(|&limit| st.caches.bytes > limit);
        let over_project = st
            .project_bytes
            .zip(cfg.max_project_size)
            .filter(|(used, limit)| used > limit);
        if tight_fs.is_some() || over_max.is_some() || over_project.is_some() {
            let mut triggers = Vec::new();
            if tight_fs.is_some() {
                triggers.push("min_free");
            }
            if over_max.is_some() {
                triggers.push("max_size");
            }
            if over_project.is_some() {
                triggers.push("max_project_size");
            }
            let text = format_low_space_text(
                cfg,
                st.caches.bytes,
                last,
                tight_fs.or_else(|| free.first()),
                over_max,
                over_project,
            );
            alarms.push(json!({
                "kind": "low_space",
                "text": text,
                "since": last.time,
                "triggers": triggers,
            }));
        }
    }

    for (path, rec) in &st.failures {
        if rec.count >= CLEAN_FAILED_THRESHOLD {
            let text = format!("缓存 {path} 连着 {} 圈删不掉：{}", rec.count, rec.error);
            let mut alarm = json!({
                "kind": "clean_failed",
                "text": text,
                "since": rec.since,
            });
            if let Some(dir) = &rec.dir {
                alarm["dir"] = json!(dir);
            }
            alarms.push(alarm);
        }
    }

    if let Some(rf) = &st.round_failure
        && rf.count >= CLEAN_FAILED_THRESHOLD
    {
        alarms.push(json!({
            "kind": "clean_failed",
            "text": format!("连着 {} 圈没清成：{}", rf.count, rf.error),
            "since": rf.since,
        }));
    }
    alarms
}

fn format_low_space_text(
    cfg: &Config,
    cache_bytes: u64,
    last: &LastRun,
    disk: Option<&FsSnapshot>,
    over_max: Option<u64>,
    over_project: Option<(u64, u64)>,
) -> String {
    let mut parts = Vec::new();
    if let Some((used, limit)) = over_project {
        parts.push(format!(
            "项目合计 {}，超过项目上限 {}（上限 {}）",
            format_bytes(used),
            format_bytes(used - limit),
            format_bytes(limit)
        ));
    }
    if let Some(limit) = over_max {
        parts.push(format!(
            "缓存合计 {}，超过上限 {}（上限 {}）",
            format_bytes(cache_bytes),
            format_bytes(cache_bytes - limit),
            format_bytes(limit),
        ));
    }
    match disk {
        Some(fs) if fs.tight => parts.push(format!(
            "磁盘空间不足，剩余 {}，低于阈值 {}（{}）",
            format_bytes(fs.free),
            cfg.min_free.describe(fs.total),
            fs.path.display()
        )),
        Some(fs) => parts.push(format!(
            "磁盘剩余 {}（{}）",
            format_bytes(fs.free),
            fs.path.display()
        )),
        None => parts.push("磁盘剩余空间未知".into()),
    }
    let head = format!("{}；上一圈无可清理的缓存", parts.join("；"));
    if last.top_kept.is_empty() {
        return head;
    }
    let top: Vec<String> = last
        .top_kept
        .iter()
        .take(3)
        .map(|k| format!("{}（{}，{}）", k.path, format_bytes(k.bytes), k.reason))
        .collect();
    format!(
        "{head}；{}看到的最大几块：{}",
        format_age(now(), last.time),
        top.join("；")
    )
}

/// 渲染给人看的 `status` 文字版。
pub fn render(report: &Value) -> String {
    let now_secs = now();
    let installed = aigit_plugin_kit::aigit::format_registration_from_json(&report["registration"])
        .unwrap_or_else(|| {
            if report["installed"] == true {
                "已登记".to_string()
            } else {
                "没登记（aigit disk install）".to_string()
            }
        });
    let auto_str = if report["auto"]["on"] == true {
        "自动清：开".to_string()
    } else {
        let why = report["auto"]["why"].as_str().unwrap_or("已关闭");
        format!("自动清：关（{why}）")
    };
    let mut lines = vec![format!("aigit-disk：{installed}；{auto_str}")];

    if let Some(last) = report["last"].as_object() {
        let ts = last["time"].as_i64().unwrap_or(0);
        let cleaned = last["cleaned"].as_u64().unwrap_or(0);
        let freed = last["freed"].as_u64().unwrap_or(0);
        lines.push(format!(
            "上一圈：{}，清了 {} 块（{}）",
            format_age(now_secs, ts),
            cleaned,
            format_bytes(freed)
        ));
    } else {
        lines.push("上一圈：还没跑过".into());
    }

    lines.extend(crate::project::render(&report["project"]));
    if let Some(balance) = report["project"].get("build_remaining") {
        lines.push(match balance.as_u64() {
            Some(bytes) => format!("共享编译还可预留 {}", format_bytes(bytes)),
            None => "共享编译额度待核算，下一轮完整清理后生效".to_string(),
        });
    }
    if let Some(caches) = report["caches"].as_object() {
        let count = caches["count"].as_u64().unwrap_or(0);
        let bytes = caches["bytes"].as_u64().unwrap_or(0);
        lines.push(format!("缓存合计：{count} 块，{}", format_bytes(bytes)));
    }

    if let Some(free) = report["free"].as_array() {
        for f in free {
            let path = f["path"].as_str().unwrap_or("");
            let avail = f["free"].as_u64().unwrap_or(0);
            let total = f["total"].as_u64().unwrap_or(0);
            let tag = if f["tight"] == true { " [紧]" } else { "" };
            lines.push(format!(
                "文件系统 {path}：剩 {} / 共 {}{tag}",
                format_bytes(avail),
                format_bytes(total)
            ));
        }
    }

    if let Some(alarms) = report["alarms"].as_array()
        && !alarms.is_empty()
    {
        lines.push("警报：".into());
        for a in alarms {
            let kind = a["kind"].as_str().unwrap_or("");
            let text = a["text"].as_str().unwrap_or("");
            lines.push(format!("  - [{kind}] {text}"));
        }
    }

    lines.join("\n")
}
