//! 一圈清理的报告结构、JSON 序列化与文字渲染（供 `sweep`、`clean`、`clean -n` 和 `du` 共用）。

use crate::find::CacheProtection;
use crate::inuse::{self, Verdict};
use crate::measure::MeasuredCache;
use crate::{format_age, format_bytes, now};
use serde::Serialize;
use serde_json::{Value, json};

/// `<缓存>` 的统一 JSON 结构（`du`、`clean`、`clean -n` 共用）。
#[derive(Debug, Clone, Serialize)]
pub struct CacheReport {
    pub path: String,
    pub bytes: u64,
    pub files: u64,
    pub why: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub written: i64,
    pub verdict: &'static str,
    pub reason: Option<&'static str>,
    pub pids: Vec<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub private_example: Option<String>,
}

impl CacheReport {
    pub fn from_measured(m: &MeasuredCache, v: &Verdict) -> Self {
        Self {
            path: m.candidate.path.to_string_lossy().into_owned(),
            bytes: m.bytes,
            files: m.files,
            why: m.candidate.why.kind_str(),
            pattern: m.candidate.why.pattern().map(str::to_string),
            owner: m.candidate.scope.owner().map(str::to_string),
            written: m.written,
            verdict: v.verdict_str(),
            reason: v.reason(),
            pids: v.pids().to_vec(),
            private_example: match &m.candidate.protection {
                Some(CacheProtection::Private(path)) => Some(path.clone()),
                _ => None,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CleanedItem {
    pub path: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FailedItem {
    pub path: String,
    pub error: String,
}

/// 一圈清理的最终输出。
#[derive(Debug, Clone)]
pub enum SweepOutcome {
    /// 锁被另一圈拿着，或动手前已变化，直接退出 0。
    Busy,
    /// 前面已有缓存清理/失败后中途遇并发变化：已处理项已写入 `state.json` 并在报告中给出。
    PartialBusy(SweepReport),
    /// 自动模式下当前平台问不出进程表，不跑。
    SkippedNoProcs,
    /// 正常跑完一圈（或预演完成）。
    Done(SweepReport),
}

#[derive(Debug, Clone)]
pub struct SweepReport {
    pub dry_run: bool,
    pub no_procs_notice: bool,
    pub cleaned: Vec<CleanedItem>,
    pub kept: Vec<CacheReport>,
    pub failed: Vec<FailedItem>,
    pub freed: u64,
    pub tight: bool,
    pub exhausted: bool,
}

impl SweepOutcome {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Busy => json!({"ok": true, "busy": true}),
            Self::PartialBusy(r) => json!({
                "ok": true, "busy": true, "dry_run": r.dry_run,
                "cleaned": r.cleaned, "kept": r.kept, "failed": r.failed,
                "freed": r.freed, "tight": r.tight, "exhausted": r.exhausted,
            }),
            Self::SkippedNoProcs => json!({
                "ok": true, "dry_run": false,
                "cleaned": [], "kept": [], "failed": [],
                "freed": 0, "tight": false, "exhausted": false,
            }),
            Self::Done(r) => json!({
                "ok": true, "dry_run": r.dry_run,
                "cleaned": r.cleaned, "kept": r.kept, "failed": r.failed,
                "freed": r.freed, "tight": r.tight, "exhausted": r.exhausted,
            }),
        }
    }

    pub fn render_text(&self) -> String {
        match self {
            Self::Busy => "aigit-disk：另一圈正在清".into(),
            Self::PartialBusy(r) => format!(
                "{}\naigit-disk：清理中途发现目录变化，已处理项已记账，其余缓存留待下次处理",
                render_report(r)
            ),
            Self::SkippedNoProcs => "aigit-disk：当前系统看不到进程，已跳过自动清理".into(),
            Self::Done(r) => render_report(r),
        }
    }
}

pub fn render_report(r: &SweepReport) -> String {
    let mut lines = Vec::new();
    let now_secs = now();
    if r.no_procs_notice {
        lines.push("这个系统上看不到进程，只看了写入时间和占位".into());
    }
    let prefix = if r.dry_run { "将清理" } else { "已清理" };
    if r.cleaned.is_empty() && r.kept.is_empty() && r.failed.is_empty() {
        lines.push("没有找到缓存目录。".into());
        return lines.join("\n");
    }
    lines.push(format!(
        "aigit-disk：{} {} 块缓存（{}），保留 {} 块{}",
        prefix,
        r.cleaned.len(),
        format_bytes(r.freed),
        r.kept.len(),
        if r.failed.is_empty() {
            String::new()
        } else {
            format!("，失败 {} 块", r.failed.len())
        }
    ));
    for c in &r.cleaned {
        lines.push(format!(
            "  [{}] {}（{}）",
            if r.dry_run { "将清" } else { "已清" },
            c.path,
            format_bytes(c.bytes)
        ));
    }
    for k in &r.kept {
        let mut why = inuse::describe_reason(k.reason, &k.pids);
        if let Some(example) = &k.private_example {
            why.push_str(&format!("（例如 {example}）"));
        }
        lines.push(format!(
            "  [留] {}（{}，{}，原因：{}）",
            k.path,
            format_bytes(k.bytes),
            format_age(now_secs, k.written),
            why
        ));
    }
    for f in &r.failed {
        lines.push(format!("  [失败] {}：{}", f.path, f.error));
    }
    if r.exhausted {
        lines.push("提示：空间仍然紧张，已无可自动清理的缓存。".into());
    }
    lines.join("\n")
}
