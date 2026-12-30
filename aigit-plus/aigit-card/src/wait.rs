//! 任务卡的定时等待：原因码、下次检查时间与写入校验。
//! 任务卡不解释具体原因（如额度），只管到点前不开工、到点后恢复通知派工。

use crate::card::{Card, Cards};
use crate::state::State;
use aigit_plugin_kit::{Result, err, now, util::format_duration};
use serde::{Deserialize, Serialize};

/// 只在展示本机定时等待时查一次底座，安装后提示随即消失。
pub fn hint(
    git: &aigit_plugin_kit::git::Git,
    card: &Card,
    installed: &mut Option<bool>,
) -> Option<&'static str> {
    if !card.here() || !card.waiting_until() {
        return None;
    }
    let enabled = installed.get_or_insert_with(|| daemon_running(git));
    (!*enabled).then_some("要到点自动续做，请在本仓库运行 aigit daemon install")
}

pub fn daemon_running(git: &aigit_plugin_kit::git::Git) -> bool {
    let status =
        aigit_plugin_kit::center::command_json(&git.common_dir, &["daemon", "status", "--json"])
            .unwrap_or_default();
    status["running"] == true
        && status["repos"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|repo| repo["dir"].as_str() == git.common_dir.to_str())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wait {
    pub reason: String,
    pub check_at: i64,
    pub since: i64,
    /// 同一次等待的开始指令。交接失败恢复时，当前指令仍可往前推进。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_order_at: Option<i64>,
}

impl Wait {
    fn new(reason: String, check_at: i64, order_at: i64) -> Self {
        Self {
            reason,
            check_at,
            since: now(),
            started_order_at: Some(order_at),
        }
    }

    pub fn is_pending(&self, at: i64) -> bool {
        at < self.check_at
    }

    pub fn summary(&self, at: i64) -> String {
        let time = format_utc(self.check_at);
        let state = if at < self.check_at {
            format!("还有 {}", format_duration(self.check_at - at))
        } else {
            "已到点".into()
        };
        format!("等 {}，到 {time}（{state}）", self.reason)
    }
}

pub fn line_tag(wait: Option<&Wait>, at: i64) -> String {
    wait.map_or_else(String::new, |w| format!(" [{}]", w.summary(at)))
}

/// 展示这张卡当前有效的等待信息（远端派工卡优先取执行机上的最新记录）。
pub fn effective<'a>(cards: &'a Cards, card: &'a Card) -> Option<&'a Wait> {
    let worker = cards.worker(card);
    if !std::ptr::eq(card, worker)
        && (worker.generation, worker.ordered_at()) >= (card.generation, card.ordered_at())
    {
        worker.wait.as_ref()
    } else {
        card.wait.as_ref()
    }
}

/// 派工重试：不带 `--wait`/`--check-at` 时沿用原有行为；带上时写入等待原因和到点时间，
/// 沿用原目录、会话、模型和思考强度。旧一轮迟到的重试被拒绝，不改动已重新安排的卡。
pub fn retry(
    card: &mut Card,
    wait_reason: Option<String>,
    check_at: Option<i64>,
    order_at: Option<i64>,
) -> Result<()> {
    let spec = match (wait_reason, check_at) {
        (Some(reason), Some(check_at)) => {
            let reason = reason.trim();
            if reason.is_empty() {
                return err("usage", "--wait 原因码不能为空");
            }
            if check_at <= 0 {
                return err("usage", "--check-at 需要有效的 Unix 秒时间戳");
            }
            Some((reason.to_owned(), check_at))
        }
        (None, None) => None,
        _ => return err("usage", "--wait 和 --check-at 要一起使用"),
    };
    if !card.here() {
        return err("not_dispatched", "只有本机派工的任务卡可以重试");
    }
    if order_at.is_some_and(|at| at != card.ordered_at()) {
        return err("changed", "任务卡已有更新的指令，忽略迟到的重试");
    }
    let order_at = card.ordered_at();
    if card.active() {
        card.state = State::Waiting;
        card.launch = None;
        card.result = None;
        card.lessons.clear();
        card.left.clear();
        card.wait = spec.map(|(reason, check_at)| Wait::new(reason, check_at, order_at));
        return Ok(());
    }
    if card.waiting()
        && let Some((reason, check_at)) = spec
        && let Some(prev) = &mut card.wait
    {
        if prev.reason == reason {
            prev.check_at = check_at;
            prev.started_order_at.get_or_insert(order_at);
        } else {
            *prev = Wait::new(reason, check_at, order_at);
        }
        return Ok(());
    }
    err("not_active", "只有正在做的任务卡可以重试")
}

/// 将 Unix 秒格式化为 `YYYY-MM-DD HH:MM:SS UTC`（不依赖平台接口）。
pub fn format_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

/// Howard Hinnant 算法：自 1970-01-01 起的天数转公历年月日。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::Plan;
    use crate::state::Pause;

    fn dispatched_active() -> Card {
        let plan = Plan {
            goal: Some("测试等待".into()),
            to: Some("codex".into()),
            model: Some("m".into()),
            effort: Some("high".into()),
            ..Plan::default()
        };
        let mut card = Card::queue("deadbeef".into(), plan, None, "0".repeat(40));
        card.dir = "/tmp/work".into();
        card.agent = Some("codex/s1".into());
        card.state = State::Active;
        card
    }

    #[test]
    fn format_utc_handles_epoch_and_leap_day() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_utc(1_709_164_800), "2024-02-29 00:00:00 UTC");
        assert_eq!(format_utc(1_798_569_900), "2026-12-29 18:45:00 UTC");
    }

    #[test]
    fn retry_validates_flags_and_preserves_session_fields() {
        let mut card = dispatched_active();
        assert_eq!(
            retry(&mut card, Some("quota".into()), None, None)
                .unwrap_err()
                .code,
            "usage"
        );
        assert_eq!(
            retry(&mut card, None, Some(100), None).unwrap_err().code,
            "usage"
        );
        assert_eq!(
            retry(&mut card, Some("  ".into()), Some(100), None)
                .unwrap_err()
                .code,
            "usage"
        );
        assert_eq!(
            retry(&mut card, Some("quota".into()), Some(0), None)
                .unwrap_err()
                .code,
            "usage"
        );

        let target = now() + 300;
        retry(&mut card, Some("quota".into()), Some(target), Some(0)).unwrap();
        assert_eq!(card.state, State::Waiting);
        assert_eq!(card.dir, "/tmp/work");
        assert_eq!(card.agent.as_deref(), Some("codex/s1"));
        assert_eq!(card.plan.model.as_deref(), Some("m"));
        assert_eq!(card.plan.effort.as_deref(), Some("high"));
        let w = card.wait.as_ref().unwrap();
        assert_eq!(w.reason, "quota");
        assert_eq!(w.check_at, target);
        let since = w.since;

        // 同一原因续延 check_at 时保留原 since。
        retry(&mut card, Some("quota".into()), Some(target + 600), Some(0)).unwrap();
        let w2 = card.wait.as_ref().unwrap();
        assert_eq!(w2.check_at, target + 600);
        assert_eq!(w2.since, since);
    }

    #[test]
    fn stale_retry_is_rejected_after_pause_or_reschedule() {
        let mut card = dispatched_active();
        card.pause(Pause::Stopped, None);
        assert!(card.wait.is_none());
        assert_eq!(
            retry(&mut card, Some("quota".into()), Some(now() + 60), Some(0))
                .unwrap_err()
                .code,
            "changed"
        );
        assert_eq!(
            retry(&mut card, Some("quota".into()), Some(now() + 60), None)
                .unwrap_err()
                .code,
            "not_active"
        );

        card.resume(None);
        card.state = State::Active;
        assert_eq!(
            retry(&mut card, Some("quota".into()), Some(now() + 60), Some(0))
                .unwrap_err()
                .code,
            "changed"
        );
        assert!(card.active());
        assert!(card.wait.is_none());
    }

    #[test]
    fn restoring_a_legacy_wait_keeps_the_original_order() {
        use crate::card::Order;

        let mut card = dispatched_active();
        let old_wait = serde_json::from_value(serde_json::json!({
            "reason":"quota", "check_at":100, "since":50,
        }))
        .unwrap();
        card.order = Some(Order { at: 95, say: None });
        card.restore_after_move(
            State::Waiting,
            Some(Order { at: 42, say: None }),
            Some(old_wait),
            None,
            false,
        );
        let restored_order = card.ordered_at();
        assert!(restored_order > 95);
        retry(
            &mut card,
            Some("quota".into()),
            Some(200),
            Some(restored_order),
        )
        .unwrap();
        let wait = card.wait.unwrap();
        assert_eq!(wait.started_order_at, Some(42));
        assert_eq!(wait.since, 50);
        assert_eq!(wait.check_at, 200);
    }
}
