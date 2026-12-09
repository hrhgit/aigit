//! 全仓唯一的事件正向清单与唤醒判断（F-08）。
//!
//! 所有需要按种类筛选事件的地方（服务器 `sync_rewound`、`serve` 监听、守护进程监听、
//! `install` 登记 `aigit.<name>.events`）共用这里的正向清单，不再各处手写排除清单或
//! `_ => true` 兜底；不认识的事件种类一律不唤醒。

use serde_json::Value;

/// 服务器 `sync_rewound` 扫描被退回主干时只关心的事件种类。
pub const SERVER_REWOUND_KINDS: &[&str] = &["main_advanced"];

/// 服务器长连接监听（`serve` -> `aigit events --kind …`）关心的事件种类。
pub const SERVER_WATCH_KINDS: &[&str] = &[
    "version",
    "closed",
    "rejected",
    "noop",
    "canceled",
    "main_advanced",
    "landed",
    "reverted",
    "landings_dropped",
];

/// 客户端监听（守护进程 `aigit events --kind …` 与 `aigit.onEvent` 按种类订阅）关心的事件种类。
pub const LOCAL_WATCH_KINDS: &[&str] = &[
    "version",
    "closed",
    "reverted",
    "main_advanced",
    "waiting",
    "enqueued",
    "canceled",
    "rejected",
];

/// 会改写或推进主干的事件种类（`daemon::watch` 仅在收到此类事件或超时时再读 `op:"main"`）。
pub const MAIN_MOVING_KINDS: &[&str] = &["main_advanced", "reverted"];

/// 某种事件是否会动主干。
pub fn is_main_moving(kind: &str) -> bool {
    MAIN_MOVING_KINDS.contains(&kind)
}

/// 拼出传给 `aigit events` 的 `--kind <种类>` 参数列表。
pub fn push_kind_args<'a>(args: &mut Vec<&'a str>, kinds: &[&'a str]) {
    for kind in kinds {
        args.push("--kind");
        args.push(kind);
    }
}

/// 拼出传给 `aigit plugin add --on-event` 的 `--events <种类>` 参数列表。
pub fn push_subscribe_args<'a>(args: &mut Vec<&'a str>, kinds: &[&'a str]) {
    for kind in kinds {
        args.push("--events");
        args.push(kind);
    }
}

/// 服务器上的一条事件是否需要叫醒机器 `machine` 跑一次同步。
/// 只对 `SERVER_WATCH_KINDS` 内的事件做自回声过滤；不认识的种类返回 `false`。
pub fn server_event_wakes(e: &Value, machine: &str) -> bool {
    let kind = e["kind"].as_str().unwrap_or("");
    let by = e["data"]["who"]["machine_id"].as_str();
    match kind {
        "version" | "closed" => machine.is_empty() || by != Some(machine),
        "rejected" | "noop" | "canceled" => {
            machine.is_empty() || by.is_none() || by == Some(machine)
        }
        "main_advanced" | "landed" | "reverted" | "landings_dropped" => true,
        _ => false,
    }
}

/// 本机中心的一条事件是否需要叫醒本机服务同步：
/// - 过滤掉 `down::import` 导入的他机版本/关闭、`down::follow_main` 同步来的主干前进、
///   以及本插件自己触发的 `queue retry`；
/// - 本机 `reverted` 不要求 `me == by`（撤回可能由他机发起）；
/// - 本机 `rejected` 立刻唤醒（便于及时把本机被他插件拒绝的请求转发取消到服务器）；
/// - 不认识的种类（含 `opened`、`branch_apart` 等）一律返回 `false`。
pub fn local_event_wakes(e: &Value, me: Option<&str>, upstream_main: Option<&str>) -> bool {
    let kind = e["kind"].as_str().unwrap_or("");
    let by = e["data"]["who"]["machine_id"].as_str();
    match kind {
        "version" | "closed" => match (me, by) {
            (Some(me), Some(by)) => me == by,
            _ => true,
        },
        "reverted" | "canceled" | "rejected" => true,
        "main_advanced" => match (upstream_main, e["data"]["to"].as_str()) {
            (Some(up), Some(to)) => up != to,
            _ => true,
        },
        "waiting" => e["data"]["by"].as_str() == Some(crate::NAME),
        "enqueued" => {
            let retry = e["data"]["retry"].as_bool().unwrap_or(false);
            let reask = e["data"]["reask"].as_bool().unwrap_or(false);
            !retry || reask
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn positive_lists_exclude_unused_and_noisy_kinds() {
        for noisy in ["opened", "branch_apart", "conflict_found", "dir_connected"] {
            assert!(!SERVER_REWOUND_KINDS.contains(&noisy));
            assert!(!SERVER_WATCH_KINDS.contains(&noisy));
            assert!(!LOCAL_WATCH_KINDS.contains(&noisy));
        }
        assert_eq!(SERVER_REWOUND_KINDS, &["main_advanced"]);
        assert!(is_main_moving("main_advanced"));
        assert!(is_main_moving("reverted"));
        assert!(!is_main_moving("version"));
    }

    #[test]
    fn server_event_wakes_uses_positive_list_and_ignores_unknown_and_opened() {
        let me = "m-alpha";
        assert!(!server_event_wakes(
            &json!({"kind": "version", "data": {"who": {"machine_id": me}}}),
            me
        ));
        assert!(server_event_wakes(
            &json!({"kind": "version", "data": {"who": {"machine_id": "m-beta"}}}),
            me
        ));
        assert!(!server_event_wakes(
            &json!({"kind": "closed", "data": {"who": {"machine_id": me}}}),
            me
        ));
        assert!(server_event_wakes(
            &json!({"kind": "closed", "data": {"who": {"machine_id": "m-beta"}}}),
            me
        ));
        assert!(server_event_wakes(
            &json!({"kind": "rejected", "data": {"who": {"machine_id": me}}}),
            me
        ));
        assert!(!server_event_wakes(
            &json!({"kind": "rejected", "data": {"who": {"machine_id": "m-beta"}}}),
            me
        ));
        assert!(server_event_wakes(
            &json!({"kind": "main_advanced", "data": {}}),
            me
        ));
        assert!(server_event_wakes(
            &json!({"kind": "landed", "data": {}}),
            me
        ));
        assert!(server_event_wakes(
            &json!({"kind": "reverted", "data": {}}),
            me
        ));
        assert!(server_event_wakes(
            &json!({"kind": "landings_dropped", "data": {}}),
            me
        ));
        for ignored in [
            "opened",
            "branch_apart",
            "conflict_found",
            "enqueued",
            "waiting",
            "future_unknown_kind",
        ] {
            assert!(
                !server_event_wakes(
                    &json!({"kind": ignored, "data": {"who": {"machine_id": "m-beta"}}}),
                    me
                ),
                "server_event_wakes 不应唤醒 {ignored}"
            );
        }
    }

    #[test]
    fn local_event_wakes_covers_rejected_any_reverted_and_ignores_unknown() {
        let me = Some("m-alpha");
        let up = Some("aaaa1111");
        assert!(local_event_wakes(
            &json!({"kind": "version", "data": {"who": {"machine_id": "m-alpha"}}}),
            me,
            up
        ));
        assert!(!local_event_wakes(
            &json!({"kind": "version", "data": {"who": {"machine_id": "m-beta"}}}),
            me,
            up
        ));
        assert!(!local_event_wakes(
            &json!({"kind": "closed", "data": {"who": {"machine_id": "m-beta"}}}),
            me,
            up
        ));
        // F-08：本机 reverted 不要求 me == by，他机发起的撤回同样唤醒。
        assert!(local_event_wakes(
            &json!({"kind": "reverted", "data": {"who": {"machine_id": "m-beta"}}}),
            me,
            up
        ));
        // F-08：本机 rejected 必须唤醒，方便及时转发取消。
        assert!(local_event_wakes(
            &json!({"kind": "rejected", "data": {"entry": 1}}),
            me,
            up
        ));
        assert!(local_event_wakes(
            &json!({"kind": "canceled", "data": {}}),
            me,
            up
        ));
        assert!(local_event_wakes(
            &json!({"kind": "main_advanced", "data": {"to": "bbbb2222"}}),
            me,
            up
        ));
        assert!(!local_event_wakes(
            &json!({"kind": "main_advanced", "data": {"to": "aaaa1111"}}),
            me,
            up
        ));
        assert!(local_event_wakes(
            &json!({"kind": "waiting", "data": {"by": "upstream"}}),
            me,
            up
        ));
        assert!(local_event_wakes(
            &json!({"kind": "enqueued", "data": {"retry": true, "reask": true}}),
            me,
            up
        ));
        assert!(!local_event_wakes(
            &json!({"kind": "enqueued", "data": {"retry": true}}),
            me,
            up
        ));
        for ignored in [
            "opened",
            "branch_apart",
            "conflict_found",
            "landed",
            "noop",
            "future_unknown_kind",
        ] {
            assert!(
                !local_event_wakes(
                    &json!({"kind": ignored, "data": {"who": {"machine_id": "m-alpha"}}}),
                    me,
                    up
                ),
                "local_event_wakes 不应唤醒 {ignored}"
            );
        }
    }
}
