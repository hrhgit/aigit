//! 服务器或本机内核错误码到客户端反应的唯一映射表。
//!
//! `up::main`、`up::requests::outcome`、`daemon::once_with_config` 与 `daemon::watch::connected`
//! 全部查这一张表，不再各写一套。

use crate::clock::Clock;
use crate::config::Config;
use crate::local::DivergenceKind;
use crate::machine::Machine;
use crate::{Error, Result};

/// 客户端拿到一个错误码后的反应。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reaction {
    /// 这一轮停下，算掉线：常驻计 `offline_since`，前台照 `offline` 处理。
    Offline,
    /// 一时的，不记警报，下一轮再来。
    Transient,
    /// 主干分叉，记客户端唯一的分叉警报格（`rewound` 或 `main_conflict`）。
    Divergence(DivergenceKind),
    /// 记与错误码同名的警报（`duplicate_machine`、`protocol`）。
    SameNameAlarm,
    /// 记 `sync` 警报，话里带上服务器给的码和原话。
    SyncAlarm,
}

/// 唯一错误反应表：客户端拿到服务器或本机内核的错误码时一律查这里。
pub fn classify(code: &str) -> Reaction {
    match code {
        "offline" | "timeout" => Reaction::Offline,
        "busy" | "main_moved" | "stale_session" | "aigit" => Reaction::Transient,
        "rewound" => Reaction::Divergence(DivergenceKind::Rewound),
        "landing_outside" | "conflict" | "unrelated" => {
            Reaction::Divergence(DivergenceKind::MainConflict)
        }
        "duplicate_machine" | "protocol" => Reaction::SameNameAlarm,
        // 退回主干所带 `upto` 已不是服务器主干：永久拒收，不重试，要人同步后重提。
        "upto_stale" => Reaction::SyncAlarm,
        _ => Reaction::SyncAlarm,
    }
}

/// 生成 `sync` 警报正文：带上错误码与原话。
pub fn sync_alarm_text(code: &str, message: &str) -> String {
    if message.is_empty() {
        format!("同步失败（{code}）")
    } else {
        format!("同步失败（{code}）：{message}")
    }
}

/// 一轮同步失败时按反应表落盘本机警报：常驻同步与前台单次同步共用这一处。
pub fn record_pass_error(
    machine: &Machine,
    cfg: &Config,
    clock: &dyn Clock,
    err: &Error,
) -> Result<Reaction> {
    let reaction = classify(&err.code);
    let now = clock.unix();
    match reaction {
        Reaction::Offline => {
            crate::daemon::offline(machine, cfg, clock)?;
        }
        Reaction::Transient => {}
        Reaction::Divergence(kind) => {
            let text = format!("本机主干分叉（{}）：{}", err.code, err.message);
            machine.state.set_divergence(kind, &text, now)?;
        }
        Reaction::SameNameAlarm => {
            machine.state.alarm(&err.code, &err.message, now)?;
        }
        Reaction::SyncAlarm => {
            let text = sync_alarm_text(&err.code, &err.message);
            machine.state.alarm("sync", &text, now)?;
        }
    }
    Ok(reaction)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reaction_table_covers_all_categories() {
        assert_eq!(classify("offline"), Reaction::Offline);
        assert_eq!(classify("timeout"), Reaction::Offline);

        for code in ["busy", "main_moved", "stale_session", "aigit"] {
            assert_eq!(classify(code), Reaction::Transient, "{code}");
        }

        assert_eq!(
            classify("rewound"),
            Reaction::Divergence(DivergenceKind::Rewound)
        );
        for code in ["landing_outside", "conflict", "unrelated"] {
            assert_eq!(
                classify(code),
                Reaction::Divergence(DivergenceKind::MainConflict),
                "{code}"
            );
        }

        assert_eq!(classify("duplicate_machine"), Reaction::SameNameAlarm);
        assert_eq!(classify("protocol"), Reaction::SameNameAlarm);

        for code in [
            "upto_stale",
            "lands_here_disabled",
            "role_conflict",
            "server",
            "unknown",
        ] {
            assert_eq!(classify(code), Reaction::SyncAlarm, "{code}");
        }
    }
}
