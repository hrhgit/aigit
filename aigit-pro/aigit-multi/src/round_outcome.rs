//! 一轮同步的选项与结果输出（JSON 与人类可读文字）。

use crate::trunk::Relation;
use serde_json::{Value, json};

/// 一轮的运行选项。
#[derive(Debug, Clone, Copy, Default)]
pub struct RoundOpts {
    /// 是否遵守 `aigit-multi.pushInterval`（常驻循环开，手动 `--once` 和 `install` 关）。
    pub respect_push_interval: bool,
    /// 强制跳过开头指纹空转快路径。
    pub force_full: bool,
    /// 允许远端本机现状单是已注销时写出更大 `seq` 接回来（`install` 传 `true`）。
    pub allow_rejoin: bool,
    /// 允许远端本机现状单 `site` 不同时按新 `site` 覆盖（`install --moved` 传 `true`）。
    pub allow_moved: bool,
}

/// 一轮结束后的摘要（`aigit multi run --once --json` 的唯一输出形状）。
#[derive(Debug, Clone, Default)]
pub struct RoundOutcome {
    pub noop: bool,
    pub pushed_main: bool,
    pub advanced_main: bool,
    pub merged_main: bool,
    pub yielded: bool,
    pub pushed_manifest: bool,
    pub pushed_versions: usize,
    pub deleted_refs: usize,
    pub push_deferred: bool,
    pub trunk_relation: Option<Relation>,
    pub remote_machines: usize,
    pub received: usize,
    pub closed: usize,
    pub waiting: usize,
    pub swept_refs: usize,
    pub ms: u64,
    /// 本轮开头读到的本机事件序号（供常驻循环推进游标，不吞并发事件）。
    pub start_event: i64,
    /// 本轮是否真正尝试了推送（供常驻循环同步试推时间）。
    pub attempted_push: bool,
}

impl RoundOutcome {
    pub fn to_json(&self) -> Value {
        json!({
            "ok": true,
            "noop": self.noop,
            "pushed_main": self.pushed_main,
            "advanced_main": self.advanced_main,
            "merged_main": self.merged_main,
            "yielded": self.yielded,
            "pushed_manifest": self.pushed_manifest,
            "pushed_versions": self.pushed_versions,
            "deleted_refs": self.deleted_refs,
            "push_deferred": self.push_deferred,
            "trunk_relation": self.trunk_relation.map(Relation::as_str),
            "remote_machines": self.remote_machines,
            "received": self.received,
            "closed": self.closed,
            "waiting": self.waiting,
            "swept_refs": self.swept_refs,
            "ms": self.ms,
        })
    }

    pub fn render_text(&self) -> String {
        if self.noop {
            format!("aigit-multi：没有变化（{} ms）", self.ms)
        } else {
            format!(
                "aigit-multi：完成一轮（{} ms；推主干={}、跟主干={}、并主干={}、让路={}、推现状单={}、推版本={}、删引用={}、收={}、关={}、等主干={}、清扫={}）",
                self.ms,
                if self.pushed_main { "是" } else { "否" },
                if self.advanced_main { "是" } else { "否" },
                if self.merged_main { "是" } else { "否" },
                if self.yielded { "是" } else { "否" },
                if self.pushed_manifest { "是" } else { "否" },
                self.pushed_versions,
                self.deleted_refs,
                self.received,
                self.closed,
                self.waiting,
                self.swept_refs,
            )
        }
    }
}
