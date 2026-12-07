//! Build and render `aigit test status [--json]`.

use crate::Result;
use crate::config::Config;
use crate::git::{Repo, short_id};
use crate::state::{BlockRecord, RunningInfo, StateDb, is_worker_locked};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct PendingInfo {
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
}

#[derive(Debug, Clone, Serialize)]
pub struct MessageInfo {
    pub block: String,
    pub commit: Option<String>,
    pub change: Option<String>,
    pub dir: Option<String>,
    pub reason: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AlertInfo {
    pub block: String,
    pub subsequent_failures: u32,
    pub culprit_commit: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    pub ok: bool,
    pub configured: bool,
    pub installed: bool,
    pub mode: String,
    pub main: Option<String>,
    pub last_tested: Option<String>,
    pub last_passed: Option<String>,
    pub running: Option<RunningInfo>,
    pub pending: PendingInfo,
    pub failures: Vec<FailureInfo>,
    pub messages: Vec<MessageInfo>,
    pub alerts: Vec<AlertInfo>,
    pub notice: Option<String>,
}

/// Collect live repository, config, lock, and state information into a `StatusReport`.
pub fn collect(repo: &Repo) -> Result<StatusReport> {
    let config = Config::load(repo)?;
    let configured = config.is_configured();
    let installed = Config::is_installed(repo)?;
    let main = repo.main_commit()?;
    let db = StateDb::open_if_exists(&repo.state_dir)?;

    let last_tested = match &db {
        Some(db) => db.get_meta("last_tested")?,
        None => None,
    };
    let last_passed = match &db {
        Some(db) => db.get_meta("last_passed")?,
        None => None,
    };

    let locked = is_worker_locked(&repo.state_dir);
    let running = if locked {
        match &db {
            Some(db) => db.get_running()?,
            None => None,
        }
        .or_else(|| {
            Some(RunningInfo {
                pid: 0,
                commit: main.clone().unwrap_or_default(),
                phase: "starting".to_string(),
                block: String::new(),
                started_at: crate::platform::now_secs(),
            })
        })
    } else {
        None
    };

    let pending = if configured {
        compute_pending(
            repo,
            main.as_deref(),
            last_tested.as_deref(),
            running.as_ref(),
        )?
    } else {
        PendingInfo {
            count: 0,
            commits: vec![],
        }
    };

    let blocks: Vec<BlockRecord> = match &db {
        Some(db) => db.list_blocks()?,
        None => vec![],
    };
    let (failures, messages, alerts) = collect_block_issues(blocks);

    let notice = if !configured {
        Some("没有配测试命令".to_string())
    } else if main.is_none() {
        Some("主干 refs/aigit/main 尚未初始化".to_string())
    } else {
        None
    };

    Ok(StatusReport {
        ok: true,
        configured,
        installed,
        mode: config.mode.as_str().to_string(),
        main,
        last_tested,
        last_passed,
        running,
        pending,
        failures,
        messages,
        alerts,
        notice,
    })
}

fn collect_block_issues(
    blocks: Vec<BlockRecord>,
) -> (Vec<FailureInfo>, Vec<MessageInfo>, Vec<AlertInfo>) {
    let mut failures = Vec::new();
    let mut messages = Vec::new();
    let mut alerts = Vec::new();

    for b in blocks {
        if b.state == "failing" || b.state == "flaky" {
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
            });
        }
        if let Some(text) = b.pending_message {
            messages.push(MessageInfo {
                block: b.display_name.clone(),
                commit: b.culprit_commit.clone(),
                change: b.culprit_change.clone(),
                dir: b.culprit_dir.clone(),
                reason: b.pending_reason.unwrap_or_else(|| "unknown".to_string()),
                text,
            });
        }
        if let Some(message) = b.alert_message {
            alerts.push(AlertInfo {
                block: b.display_name.clone(),
                subsequent_failures: b.subsequent_failures,
                culprit_commit: b.culprit_commit.clone(),
                message,
            });
        }
    }
    (failures, messages, alerts)
}

fn compute_pending(
    repo: &Repo,
    main: Option<&str>,
    last_tested: Option<&str>,
    running: Option<&RunningInfo>,
) -> Result<PendingInfo> {
    let Some(main) = main else {
        return Ok(PendingInfo {
            count: 0,
            commits: vec![],
        });
    };
    let anchor = running.map(|r| r.commit.as_str()).or(last_tested);
    let commits = match anchor {
        None => vec![main.to_string()],
        Some(from) if from == main => vec![],
        Some(from) => match repo.first_parent_chain(from, main)? {
            Some(list) => list,
            None => vec![main.to_string()],
        },
    };
    Ok(PendingInfo {
        count: commits.len(),
        commits,
    })
}

/// Render human-readable Chinese status text.
pub fn render_text(s: &StatusReport) -> String {
    let mut lines = Vec::new();
    let inst = if s.installed {
        "已登记"
    } else {
        "未登记"
    };
    lines.push(format!("aigit-test（模式：{}，onEvent：{}）", s.mode, inst));
    if let Some(notice) = &s.notice {
        lines.push(format!("提示：{notice}"));
    }
    let fmt_opt = |v: &Option<String>| v.as_deref().map(short_id).unwrap_or("无").to_string();
    lines.push(format!(
        "主干：{}  上次测过：{}  上次通过：{}",
        fmt_opt(&s.main),
        fmt_opt(&s.last_tested),
        fmt_opt(&s.last_passed)
    ));

    if let Some(r) = &s.running {
        lines.push(format!(
            "正在运行：{} 块 {}（提交 {}，pid {}）",
            r.phase,
            r.block,
            short_id(&r.commit),
            r.pid
        ));
    } else {
        lines.push("正在运行：无".to_string());
    }

    if s.pending.count == 0 {
        lines.push("攒着没测的落地：0".to_string());
    } else {
        let preview: Vec<&str> = s
            .pending
            .commits
            .iter()
            .take(5)
            .map(|c| short_id(c))
            .collect();
        lines.push(format!(
            "攒着没测的落地：{}（{}）",
            s.pending.count,
            preview.join(", ")
        ));
    }

    if !s.failures.is_empty() {
        lines.push("已知的失败：".to_string());
        for f in &s.failures {
            if f.state == "flaky" {
                lines.push(format!("  - {}：时好时坏（不怪任何落地）", f.block));
            } else {
                let mut row = format!("  - {}：失败", f.block);
                if f.timed_out {
                    row.push_str("（超时）");
                }
                if let Some(c) = &f.culprit {
                    row.push_str(&format!("，源自 {}", short_id(&c.commit)));
                    if let Some(ch) = &c.change {
                        row.push_str(&format!("，改动 {}", short_id(ch)));
                    }
                    if let Some(dir) = &c.dir {
                        row.push_str(&format!("，目录 {dir}"));
                    }
                }
                if f.subsequent_failures > 0 {
                    row.push_str(&format!("，之后又测了 {} 次仍失败", f.subsequent_failures));
                }
                lines.push(row);
            }
        }
    }

    if !s.messages.is_empty() {
        lines.push("待转告的话（未能送达 agent）：".to_string());
        for m in &s.messages {
            lines.push(format!("  - [{} / {}] {}", m.block, m.reason, m.text));
        }
    }

    if !s.alerts.is_empty() {
        lines.push("警报：".to_string());
        for a in &s.alerts {
            lines.push(format!("  - {}", a.message));
        }
    }

    lines.join("\n")
}
