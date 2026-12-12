//! 远端层的故障注入与暂停协议（全插件唯一一处读 `AIGIT_TEST_PAUSE` 与 `AIGIT_TEST_ERRORPOINT`）。

use crate::remote_parse::RemoteError;
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FaultMode {
    None,
    Offline,
    Timeout,
    Auth,
    LostReply,
    KillBefore,
    KillAfter,
}

pub(crate) fn check_errorpoint(action: &str, call_n: usize) -> FaultMode {
    let Ok(spec) = std::env::var("AIGIT_TEST_ERRORPOINT") else {
        return FaultMode::None;
    };
    parse_errorpoint(&spec, action, call_n)
}

pub(crate) fn parse_errorpoint(spec: &str, action: &str, call_n: usize) -> FaultMode {
    for part in spec.split(',') {
        let part = part.trim();
        let Some((lhs, rhs)) = part.split_once('=') else {
            continue;
        };
        let (act, nth) = match lhs.trim().split_once(':') {
            Some((a, n)) => (a.trim(), Some(n.trim())),
            None => (lhs.trim(), None),
        };
        if act != action {
            continue;
        }
        let matched = match nth {
            None => call_n == 1,
            Some("*") => true,
            Some(n) => n.parse::<usize>().ok() == Some(call_n),
        };
        if !matched {
            continue;
        }
        return match rhs.trim() {
            "offline" | "fail" => FaultMode::Offline,
            "timeout" => FaultMode::Timeout,
            "auth" => FaultMode::Auth,
            "lost_reply" => FaultMode::LostReply,
            "kill_before" => FaultMode::KillBefore,
            "kill_after" => FaultMode::KillAfter,
            _ => FaultMode::None,
        };
    }
    FaultMode::None
}

pub(crate) fn apply_before_fault(
    mode: FaultMode,
    action: &str,
) -> std::result::Result<(), RemoteError> {
    match mode {
        FaultMode::Offline => Err(RemoteError::Offline(format!(
            "故障注入：{action} 失败（offline）"
        ))),
        FaultMode::Timeout => Err(RemoteError::Timeout(format!(
            "故障注入：远端命令 `{action}` 超时"
        ))),
        FaultMode::Auth => Err(RemoteError::Auth(format!(
            "故障注入：{action} 被拒（auth）"
        ))),
        FaultMode::KillBefore => std::process::exit(86),
        FaultMode::None | FaultMode::LostReply | FaultMode::KillAfter => Ok(()),
    }
}

pub(crate) fn apply_after_fault(
    mode: FaultMode,
    action: &str,
) -> std::result::Result<(), RemoteError> {
    match mode {
        FaultMode::LostReply => Err(RemoteError::Offline(format!(
            "故障注入：{action} 已到达远端但回答丢失"
        ))),
        FaultMode::KillAfter => std::process::exit(86),
        FaultMode::None
        | FaultMode::Offline
        | FaultMode::Timeout
        | FaultMode::Auth
        | FaultMode::KillBefore => Ok(()),
    }
}

/// 照内核 `AIGIT_TEST_PAUSE` 协议停在指定点：写 `<dir>/reached`，等 `<dir>/go` 出现并删掉。
/// 写法：`<point>[:<N>]=<dir>`，`<point>` 为 `before_ask`/`after_ask`/`before_fetch`/
/// `after_fetch`/`before_push`/`after_push`，`<N>` 省略时为 1，`*` 为每次。
pub(crate) fn maybe_pause(point: &str, call_n: usize) {
    let Ok(spec) = std::env::var("AIGIT_TEST_PAUSE") else {
        return;
    };
    let Some((lhs, dir)) = spec.split_once('=') else {
        return;
    };
    let (name, nth) = match lhs.trim().split_once(':') {
        Some((p, n)) => (p.trim(), Some(n.trim())),
        None => (lhs.trim(), None),
    };
    if name != point {
        return;
    }
    let matched = match nth {
        None => call_n == 1,
        Some("*") => true,
        Some(n) => n.parse::<usize>().ok() == Some(call_n),
    };
    if !matched {
        return;
    }
    let dir = Path::new(dir);
    // 仅测试同步点文件；写失败则超时自行继续，不中断测试主流程。
    let _ = std::fs::write(dir.join("reached"), "");
    let until = Instant::now() + Duration::from_secs(30);
    while std::fs::remove_file(dir.join("go")).is_err() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_errorpoint_rules() {
        assert_eq!(
            parse_errorpoint("push:2=lost_reply", "push", 1),
            FaultMode::None
        );
        assert_eq!(
            parse_errorpoint("push:2=lost_reply", "push", 2),
            FaultMode::LostReply
        );
        assert_eq!(
            parse_errorpoint("ask=offline,push:*=auth", "ask", 1),
            FaultMode::Offline
        );
        assert_eq!(
            parse_errorpoint("ask=offline,push:*=auth", "push", 5),
            FaultMode::Auth
        );
    }
}
