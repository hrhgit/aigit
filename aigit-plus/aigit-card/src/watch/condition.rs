use crate::card::{Card, Cards};
use aigit_plugin_kit::{Error, Result, err, now, util::format_duration};
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Args)]
pub struct Options {
    /// 指定时间，带时区，如 2030-01-01T09:00:00+08:00。可同时指定 --every
    #[arg(long)]
    at: Option<jiff::Timestamp>,
    /// 每隔多久执行一次，如 30m、2h、1d
    #[arg(long, value_parser = duration)]
    every: Option<i64>,
    /// 完成的任务卡号，* 表示以后完成的每张普通卡
    #[arg(long, conflicts_with_all = ["at", "every"])]
    completed: Option<String>,
    /// 超出预估时长的任务卡号，* 表示每张普通卡
    #[arg(long, requires = "estimate", conflicts_with_all = ["at", "every", "completed"])]
    overdue: Option<String>,
    /// 从任务开工算起的预估时长，如 45m
    #[arg(long, requires = "overdue", value_parser = duration)]
    estimate: Option<i64>,
    /// 主干测试块或完整用例名，* 表示所有失败块
    #[arg(long, conflicts_with_all = ["at", "every", "completed", "overdue"])]
    test_failed: Option<String>,
}

fn duration(input: &str) -> std::result::Result<i64, String> {
    let invalid = || "请用正整数加 s、m、h 或 d 表示时长，如 30m".to_string();
    let unit = match input.chars().last() {
        Some('s') => 1,
        Some('m') => 60,
        Some('h') => 3600,
        Some('d') => 86400,
        _ => return Err(invalid()),
    };
    input[..input.len() - 1]
        .parse::<i64>()
        .ok()
        .filter(|v| *v > 0)
        .and_then(|n| n.checked_mul(unit))
        .ok_or_else(invalid)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Condition {
    Clock { at: i64, every: Option<i64> },
    Completed { card: String },
    Overdue { card: String, seconds: i64 },
    TestFailed { name: String },
}

impl Options {
    pub fn resolve(self, cards: &Cards) -> Result<Condition> {
        let resolve = |id: String| -> Result<String> {
            if id == "*" {
                return Ok(id);
            }
            Ok(cards.items[cards.find(&id)?].id.clone())
        };
        if let Some(id) = self.completed {
            return Ok(Condition::Completed { card: resolve(id)? });
        }
        if let (Some(id), Some(seconds)) = (self.overdue, self.estimate) {
            return Ok(Condition::Overdue {
                card: resolve(id)?,
                seconds,
            });
        }
        if let Some(name) = self.test_failed {
            if name.trim().is_empty() {
                return err("usage", "请写明测试块或用例名");
            }
            return Ok(Condition::TestFailed { name });
        }
        let at = match (self.at, self.every) {
            (Some(time), _) => time.as_second(),
            (None, Some(interval)) => now()
                .checked_add(interval)
                .ok_or_else(|| Error::new("usage", "时间超出范围"))?,
            _ => {
                return err(
                    "usage",
                    "请选择 --at、--every、--completed、--overdue 或 --test-failed",
                );
            }
        };
        Ok(Condition::Clock {
            at,
            every: self.every,
        })
    }
}

pub struct Event {
    pub key: String,
    pub reason: String,
}

impl Condition {
    pub fn label(&self) -> String {
        match self {
            Self::Clock { at, every } => format!(
                "{}{}",
                crate::wait::format_utc(*at),
                every
                    .map(|s| format!("，每 {}", format_duration(s)))
                    .unwrap_or_default()
            ),
            Self::Completed { card } => format!("任务卡 {card} 完成"),
            Self::Overdue { card, seconds } => {
                format!("任务卡 {card} 超过 {}", format_duration(*seconds))
            }
            Self::TestFailed { name } => format!("测试 {name} 失败"),
        }
    }
    pub fn single(&self) -> bool {
        match self {
            Self::Clock { every, .. } => every.is_none(),
            Self::Completed { card } | Self::Overdue { card, .. } => card != "*",
            Self::TestFailed { .. } => false,
        }
    }
    pub fn matches_card(&self, source: &Card, at: i64) -> Option<Event> {
        let reason = match self {
            Self::Completed { card } if (card == "*" || card == &source.id) && source.done() => {
                format!("任务卡 {} 已完成", source.id)
            }
            Self::Overdue { card, seconds }
                if (card == "*" || card == &source.id)
                    && source.active()
                    && source.result.is_none()
                    && at.saturating_sub(source.start) >= *seconds =>
            {
                format!(
                    "任务卡 {} 仍在执行，已达到预估时长 {}",
                    source.id,
                    format_duration(*seconds)
                )
            }
            _ => return None,
        };
        Some(Event {
            key: source.id.clone(),
            reason,
        })
    }
    pub fn events(
        &self,
        cards: &Cards,
        failures: &[Value],
        at: i64,
        seen: &mut BTreeSet<String>,
    ) -> Vec<Event> {
        let mut events = Vec::new();
        match self {
            Self::Clock { at: due, .. } => {
                if at >= *due {
                    events.push(Event {
                        key: due.to_string(),
                        reason: format!("定时任务到点 {}", crate::wait::format_utc(*due)),
                    })
                }
            }
            Self::TestFailed { name } => {
                let mut present = BTreeSet::new();
                for failure in failures {
                    let Some(block) = failure["block"].as_str() else {
                        continue;
                    };
                    if failure["unverified"] == true
                        || failure["timed_out"] == true
                        || failure["state"] != "failing"
                    {
                        present.insert(block.to_owned());
                        continue;
                    }
                    if name != "*"
                        && name != block
                        && !failure["failed_tests"]
                            .as_array()
                            .is_some_and(|cases| cases.iter().any(|case| case == name))
                    {
                        continue;
                    }
                    present.insert(block.to_owned());
                    let commit = failure["since_commit"].as_str().unwrap_or("未知");
                    events.push(Event {
                        key: block.to_owned(),
                        reason: format!("主干测试 {name} 失败，测试块 {block}，起始提交 {commit}"),
                    });
                }
                // 只有明确恢复的测试才重新布置。读取失败或结论未知时保留原记录。
                seen.retain(|key| present.contains(key));
            }
            Self::Completed { card: target } | Self::Overdue { card: target, .. } => {
                for card in &cards.items {
                    if (target == "*" && (card.plan.watch.is_some() || card.message.is_some()))
                        || (target != "*" && target != &card.id)
                        || seen.contains(&card.id)
                        || card.ephemeral
                        || !cards.visible(card)
                    {
                        continue;
                    }
                    let source = cards.worker(card);
                    if !source.unavailable
                        && let Some(event) = self.matches_card(source, at)
                    {
                        events.push(event)
                    }
                }
            }
        }
        events.retain(|e| !seen.contains(&e.key));
        events
    }
}
