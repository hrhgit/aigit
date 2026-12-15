//! `aigit disk prune` 的固定 JSON 结构与中文文字渲染。

use crate::format_bytes;
use crate::owned::Unproven;
use serde::Serialize;
use serde_json::{Value, json};

pub const REASON_MAIN: &str = "main";
pub const REASON_LOCKED: &str = "locked";
pub const REASON_OPEN_CHANGE: &str = "open_change";
pub const REASON_DIRTY: &str = "dirty";
pub const REASON_NOT_IN_TRUNK: &str = "not_in_trunk";
pub const REASON_OTHER_IGNORED: &str = "other_ignored";
/// 挡住回收的被忽略文件全是缺少安全依据的生成物（见 `owned`）。
pub const REASON_GENERATED_UNPROVEN: &str = "generated_unproven";
pub const REASON_REMOVE_FAILED: &str = "remove_failed";

/// `prune` 对单个工作目录的结论与结果（固定 JSON 字段）。
#[derive(Debug, Clone, Serialize)]
pub struct PruneDirEntry {
    pub dir: String,
    pub branch: Option<String>,
    /// 实际是否已从磁盘删掉（`-n` 预演、保留或失败均为 `false`）。
    pub pruned: bool,
    /// `"prune"` | `"keep"` | `"failed"`。
    pub verdict: &'static str,
    /// 不删或失败的固定原因码；可删/已删时为 `null`。
    pub reason: Option<&'static str>,
    /// 给人看的一句话说明。
    pub message: String,
    /// 释放（或 `-n` 下预计释放）的字节数；保留/失败时为 0。
    pub freed: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub written: Option<i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pids: Vec<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ignored: Vec<String>,
    /// `ignored` 里缺少安全依据的生成物及原因（`unrecorded` / `changed` / `not_file`）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unproven: Vec<Unproven>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
}

impl PruneDirEntry {
    /// 构造一条“保留”记录（其余可选字段为空）。
    pub fn keep(
        dir: impl Into<String>,
        branch: Option<String>,
        reason: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            dir: dir.into(),
            branch,
            pruned: false,
            verdict: "keep",
            reason: Some(reason),
            message: message.into(),
            freed: 0,
            written: None,
            pids: Vec::new(),
            ignored: Vec::new(),
            unproven: Vec::new(),
            change: None,
        }
    }

    /// 构造一条“删除失败”记录。
    pub fn failed(
        dir: impl Into<String>,
        branch: Option<String>,
        written: Option<i64>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            dir: dir.into(),
            branch,
            pruned: false,
            verdict: "failed",
            reason: Some(REASON_REMOVE_FAILED),
            message: message.into(),
            freed: 0,
            written,
            pids: Vec::new(),
            ignored: Vec::new(),
            unproven: Vec::new(),
            change: None,
        }
    }

    /// 构造一条“可删 / 已删”记录。
    pub fn pruned_entry(
        dir: impl Into<String>,
        branch: Option<String>,
        pruned: bool,
        written: i64,
        freed: u64,
        message: impl Into<String>,
    ) -> Self {
        Self {
            dir: dir.into(),
            branch,
            pruned,
            verdict: "prune",
            reason: None,
            message: message.into(),
            freed,
            written: Some(written),
            pids: Vec::new(),
            ignored: Vec::new(),
            unproven: Vec::new(),
            change: None,
        }
    }
}

/// `prune` 的完整运行结果。
#[derive(Debug, Clone)]
pub enum PruneOutcome {
    /// 另一圈清理或回收正拿着排他锁，退出码 0。
    Busy,
    Done(PruneReport),
}

#[derive(Debug, Clone)]
pub struct PruneReport {
    pub dry_run: bool,
    pub expire: String,
    pub no_procs_notice: bool,
    pub dirs: Vec<PruneDirEntry>,
    pub freed: u64,
    pub skipped_procs: Option<usize>,
    pub notes: Vec<String>,
}

impl PruneOutcome {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Busy => json!({"ok": true, "busy": true}),
            Self::Done(r) => {
                let mut notes = r.notes.clone();
                if let Some(n) = r.skipped_procs
                    && n > 0
                {
                    notes.push(crate::du::format_skipped_procs_note(n));
                }
                json!({
                    "ok": true,
                    "dry_run": r.dry_run,
                    "expire": r.expire,
                    "dirs": r.dirs,
                    "freed": r.freed,
                    "skipped_procs": r.skipped_procs,
                    "notes": notes,
                })
            }
        }
    }

    pub fn render_text(&self) -> String {
        self.render_text_with_verbose(false)
    }

    pub fn render_text_with_verbose(&self, verbose: bool) -> String {
        match self {
            Self::Busy => "aigit-disk：另一圈正在清".into(),
            Self::Done(r) => render_report_with_verbose(r, verbose),
        }
    }
}

pub fn render_report(r: &PruneReport) -> String {
    render_report_with_verbose(r, false)
}

pub fn render_report_with_verbose(r: &PruneReport, verbose: bool) -> String {
    let mut lines = Vec::new();
    if r.no_procs_notice {
        lines.push("这个系统上看不到进程，只看了写入时间、占位和改动状态".into());
    }
    if r.dirs.is_empty() {
        lines.push("没有可检查的工作目录。".into());
        return lines.join("\n");
    }

    let prune_cnt = r.dirs.iter().filter(|d| d.verdict == "prune").count();
    let keep_cnt = r.dirs.iter().filter(|d| d.verdict == "keep").count();
    let fail_cnt = r.dirs.iter().filter(|d| d.verdict == "failed").count();
    let verb = if r.dry_run { "将删除" } else { "已删除" };
    let fail_part = if fail_cnt == 0 {
        String::new()
    } else {
        format!("，失败 {fail_cnt} 个")
    };
    lines.push(format!(
        "aigit-disk：{verb} {prune_cnt} 个工作目录（{}，到期线 {}），保留 {keep_cnt} 个{fail_part}",
        format_bytes(r.freed),
        r.expire,
    ));

    for d in &r.dirs {
        let branch = d.branch.as_deref().unwrap_or("(游离)");
        match d.verdict {
            "prune" => {
                let tag = if r.dry_run { "将删" } else { "已删" };
                lines.push(format!(
                    "  [{tag}] {} ({branch})（{}）— {}",
                    d.dir,
                    format_bytes(d.freed),
                    d.message
                ));
            }
            "failed" => {
                lines.push(format!("  [失败] {} ({branch}) — {}", d.dir, d.message));
            }
            _ => {
                lines.push(format!("  [留] {} ({branch}) — {}", d.dir, d.message));
            }
        }
    }

    for note in &r.notes {
        lines.push(format!("提示：{note}"));
    }
    if verbose
        && let Some(n) = r.skipped_procs
        && n > 0
    {
        lines.push(format!("提示：{}", crate::du::format_skipped_procs_note(n)));
    }

    lines.join("\n")
}

/// 把挡住 `prune` 的被忽略文件列表拼成简短的一句话（最多列 10 项）；缺依据的生成物注明原因。
pub fn format_ignored_list(paths: &[String], unproven: &[Unproven]) -> String {
    const LIMIT: usize = 10;
    let show = |p: &String| match unproven.iter().find(|u| &u.path == p) {
        Some(u) => format!("{p}（{}）", unproven_label(u.why)),
        None => p.clone(),
    };
    let head: Vec<String> = paths.iter().take(LIMIT).map(show).collect();
    let lead = if !paths.is_empty() && paths.len() == unproven.len() {
        "生成物缺少安全依据"
    } else {
        "存在其它被忽略文件"
    };
    if paths.len() <= LIMIT {
        format!("{lead}：{}", head.join("、"))
    } else {
        format!("{lead}：{} 等共 {} 项", head.join("、"), paths.len())
    }
}

fn unproven_label(why: &str) -> &'static str {
    match why {
        "changed" => "装好后被改过",
        "not_file" => "不是普通文件",
        _ => "没有生成物清单记录",
    }
}

/// 拼出删除或预演删工作目录时保留分支的提示句。
pub fn format_prune_message(branch: Option<&str>, dry_run: bool) -> String {
    match (branch, dry_run) {
        (Some(b), true) => format!("满足删除条件（分支 {b} 将保留，可用 git worktree add 找回）"),
        (Some(b), false) => {
            format!("已删除（分支 {b} 已保留，要找回可运行 git worktree add <目录> {b}）")
        }
        (None, true) => "满足删除条件（游离 HEAD）".into(),
        (None, false) => "已删除（游离 HEAD）".into(),
    }
}
