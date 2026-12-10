//! 警报的单一清单：每种警报只在这里登记一次（归属端、清除策略、存储位置、
//! 是否属于主干分叉类、给人看的说明）。`dismiss`、`local`、`server_state`、`machine`、
//! `reset`、`status`、`server` 和 `--help` 全部查这一张表。

use crate::local::DivergenceKind;

/// 警报归哪一端记。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    Client,
    Server,
    /// 两端都可能出现（如 `lands_here_disabled`、`role_conflict`）。
    Both,
}

/// 警报怎么清。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearPolicy {
    /// 同步成功一轮（没再出现）即在 `Machine::pass` 末尾自动清。
    AutoOnSyncSuccess,
    /// 对应状态恢复/条件消除时自动清（不能手动 `dismiss`）。
    AutoWhenResolved,
    /// 一次性警报，需要人运行 `aigit upstream dismiss`。
    OneShotDismiss,
}

/// 警报在存储中的位置（决定 `dismiss` 去哪张表清）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    /// 客户端 `state.db:alarms`。
    ClientDb,
    /// 服务器 `server.db:server_alarms`。
    ServerDb,
    /// 服务器 `mail.db:mail`（记 `dismissed` 列）。
    MailDb,
    /// 只读实时计算（`status` 动态生成，不落警报表）。
    Computed,
}

/// 一种警报的单一登记项。
#[derive(Debug, Clone, Copy)]
pub struct AlarmSpec {
    /// 精确名，或带尾冒号的前缀（如 `"cancel_late:"`）。
    pub pattern: &'static str,
    /// 给人看的模式名（如 `"cancel_late:*"`、`"mail:failed:<号>"`）。
    pub display: &'static str,
    pub owner: Owner,
    pub clear: ClearPolicy,
    pub store: Store,
    /// 是否属于客户端主干分叉类（同步汇报给服务器、`reset` 与身份作废时一起清）。
    pub divergence: bool,
    /// 状态型警报说明怎么自动清；一次性警报说明是什么。
    pub help: &'static str,
}

impl AlarmSpec {
    pub const fn is_prefix(&self) -> bool {
        let bytes = self.pattern.as_bytes();
        !bytes.is_empty() && bytes[bytes.len() - 1] == b':'
    }

    pub fn matches(&self, kind: &str) -> bool {
        if self.is_prefix() {
            kind.starts_with(self.pattern)
        } else {
            kind == self.pattern
        }
    }

    pub const fn dismissible(&self) -> bool {
        matches!(self.clear, ClearPolicy::OneShotDismiss)
    }
}

/// 全插件唯一的警报清单。
pub const CATALOG: &[AlarmSpec] = &[
    // --- 客户端同步成功即自动清（AutoOnSyncSuccess）---
    AlarmSpec {
        pattern: "offline",
        display: "offline",
        owner: Owner::Client,
        clear: ClearPolicy::AutoOnSyncSuccess,
        store: Store::ClientDb,
        divergence: false,
        help: "连上服务器并同步成功后会自动清除",
    },
    AlarmSpec {
        pattern: "sync",
        display: "sync",
        owner: Owner::Client,
        clear: ClearPolicy::AutoOnSyncSuccess,
        store: Store::ClientDb,
        divergence: false,
        help: "下一次同步成功后会自动清除",
    },
    AlarmSpec {
        pattern: "protocol",
        display: "protocol",
        owner: Owner::Client,
        clear: ClearPolicy::AutoOnSyncSuccess,
        store: Store::ClientDb,
        divergence: false,
        help: "两端协议版本一致并重连后会自动清除",
    },
    AlarmSpec {
        pattern: "duplicate_machine",
        display: "duplicate_machine",
        owner: Owner::Client,
        clear: ClearPolicy::AutoOnSyncSuccess,
        store: Store::ClientDb,
        divergence: false,
        help: "各自删掉重复仓库的 .git/aigit/ 并重新 git clone / aigit init 重建中心后会自动清除",
    },
    // --- 状态型：对应条件恢复后自动清（AutoWhenResolved）---
    AlarmSpec {
        pattern: "not_installed",
        display: "not_installed",
        owner: Owner::Client,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::ClientDb,
        divergence: false,
        help: "运行 aigit upstream install 设上 aigit.landHere false 并登记插件后会自动清除",
    },
    AlarmSpec {
        pattern: "lands_here_disabled",
        display: "lands_here_disabled",
        owner: Owner::Both,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::Computed,
        divergence: false,
        help: "清除本仓库上的 aigit.landHere false 后会自动清除",
    },
    AlarmSpec {
        pattern: "role_conflict",
        display: "role_conflict",
        owner: Owner::Both,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::Computed,
        divergence: false,
        help: "按警报说明补齐配置或运行 aigit upstream uninstall 解决角色冲突后会自动清除",
    },
    AlarmSpec {
        pattern: DivergenceKind::Rewound.as_str(),
        display: DivergenceKind::Rewound.as_str(),
        owner: Owner::Client,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::ClientDb,
        divergence: true,
        help: "运行 aigit upstream reset 把本机主干对齐到服务器主干后会自动清除",
    },
    AlarmSpec {
        pattern: DivergenceKind::MainConflict.as_str(),
        display: DivergenceKind::MainConflict.as_str(),
        owner: Owner::Client,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::ClientDb,
        divergence: true,
        help: "解决主干冲突或运行 aigit upstream reset 对齐到服务器主干后会自动清除",
    },
    AlarmSpec {
        pattern: "config",
        display: "config",
        owner: Owner::Client,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::ClientDb,
        divergence: false,
        help: "修好 aigit-upstream 配置后会自动清除",
    },
    AlarmSpec {
        pattern: "merge_rules_mismatch",
        display: "merge_rules_mismatch",
        owner: Owner::Client,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::ClientDb,
        divergence: false,
        help: "对齐本机与服务器的合并规则后会自动清除",
    },
    AlarmSpec {
        pattern: "apart:",
        display: "apart:*",
        owner: Owner::Server,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::ServerDb,
        divergence: false,
        help: "该机器对齐主干并同步后会自动清除；若机器已退役或重建，请在服务器运行 aigit upstream machine forget <机器号>",
    },
    AlarmSpec {
        pattern: "client_apart:",
        display: "client_apart:*",
        owner: Owner::Server,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::ServerDb,
        divergence: false,
        help: "该机器对齐主干并同步后会自动清除；若机器已退役或重建，请在服务器运行 aigit upstream machine forget <机器号>",
    },
    AlarmSpec {
        pattern: "machine_offline:",
        display: "machine_offline:*",
        owner: Owner::Server,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::Computed,
        divergence: false,
        help: "该机器重新连上服务器并同步后会自动清除；若机器已退役或重建，请在服务器运行 aigit upstream machine forget <机器号>",
    },
    AlarmSpec {
        pattern: "send:",
        display: "send:*",
        owner: Owner::Client,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::ClientDb,
        divergence: false,
        help: "该改动成功送到服务器或关闭后会自动清除",
    },
    AlarmSpec {
        pattern: "server_closed:",
        display: "server_closed:*",
        owner: Owner::Client,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::ClientDb,
        divergence: false,
        help: "本机关掉该改动（或服务器重开并成功发送）后会自动清除",
    },
    AlarmSpec {
        pattern: "local_mail:",
        display: "local_mail:*",
        owner: Owner::Client,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::Computed,
        divergence: false,
        help: "同步把本机未回报的信件状态回报给服务器后会自动清除",
    },
    AlarmSpec {
        pattern: "mail:stale:",
        display: "mail:stale:*",
        owner: Owner::Server,
        clear: ClearPolicy::AutoWhenResolved,
        store: Store::Computed,
        divergence: false,
        help: "该信仍处于等待对方取走/回报的状态，对方同步跑完或回报异常后会自动清除",
    },
    // --- 一次性警报：可手动 dismiss（OneShotDismiss）---
    AlarmSpec {
        pattern: "cancel_late:",
        display: "cancel_late:*",
        owner: Owner::Client,
        clear: ClearPolicy::OneShotDismiss,
        store: Store::ClientDb,
        divergence: false,
        help: "取消晚于落地留下的提醒",
    },
    AlarmSpec {
        pattern: "server_changed",
        display: "server_changed",
        owner: Owner::Client,
        clear: ClearPolicy::OneShotDismiss,
        store: Store::ClientDb,
        divergence: false,
        help: "上游服务器已更换的提醒",
    },
    AlarmSpec {
        pattern: "mailbox_reset",
        display: "mailbox_reset",
        owner: Owner::Client,
        clear: ClearPolicy::OneShotDismiss,
        store: Store::ClientDb,
        divergence: false,
        help: "服务器信箱已重建的提醒",
    },
    AlarmSpec {
        pattern: "machine_changed",
        display: "machine_changed",
        owner: Owner::Client,
        clear: ClearPolicy::OneShotDismiss,
        store: Store::ClientDb,
        divergence: false,
        help: "本机机器号已重建的提醒",
    },
    AlarmSpec {
        pattern: "duplicate_machine:",
        display: "duplicate_machine:*",
        owner: Owner::Server,
        clear: ClearPolicy::OneShotDismiss,
        store: Store::ServerDb,
        divergence: false,
        help: "服务器上记录的同号冲突提醒",
    },
    AlarmSpec {
        pattern: "mail:failed:",
        display: "mail:failed:<号>",
        owner: Owner::Server,
        clear: ClearPolicy::OneShotDismiss,
        store: Store::MailDb,
        divergence: false,
        help: "服务器上执行失败的信提醒",
    },
    AlarmSpec {
        pattern: "mail:aborted:",
        display: "mail:aborted:<号>",
        owner: Owner::Server,
        clear: ClearPolicy::OneShotDismiss,
        store: Store::MailDb,
        divergence: false,
        help: "服务器上已中断的信提醒",
    },
    AlarmSpec {
        pattern: "mail:dir_gone:",
        display: "mail:dir_gone:<号>",
        owner: Owner::Server,
        clear: ClearPolicy::OneShotDismiss,
        store: Store::MailDb,
        divergence: false,
        help: "服务器上目标目录已删除的信提醒",
    },
    AlarmSpec {
        pattern: "mail:unknown:",
        display: "mail:unknown:<号>",
        owner: Owner::Server,
        clear: ClearPolicy::OneShotDismiss,
        store: Store::MailDb,
        divergence: false,
        help: "服务器上处于不认识状态的信提醒",
    },
];

/// 按精确匹配优先、最长前缀次之查找警报元数据。
pub fn lookup(kind: &str) -> Option<&'static AlarmSpec> {
    if let Some(exact) = CATALOG.iter().find(|s| !s.is_prefix() && s.pattern == kind) {
        return Some(exact);
    }
    CATALOG
        .iter()
        .filter(|s| s.is_prefix() && kind.starts_with(s.pattern))
        .max_by_key(|s| s.pattern.len())
}

/// 全部客户端主干分叉类警报名（`rewound`、`main_conflict`）。
pub fn divergence_kinds() -> impl Iterator<Item = &'static str> {
    CATALOG.iter().filter(|s| s.divergence).map(|s| s.pattern)
}

/// `kind` 是否属于客户端主干分叉类警报。
pub fn is_divergence(kind: &str) -> bool {
    CATALOG.iter().any(|s| s.divergence && s.pattern == kind)
}

/// 同步成功一轮后自动清除的客户端落库警报。
pub fn client_auto_clear_on_sync_success() -> impl Iterator<Item = &'static str> {
    CATALOG
        .iter()
        .filter(|s| {
            s.store == Store::ClientDb
                && !s.is_prefix()
                && s.clear == ClearPolicy::AutoOnSyncSuccess
        })
        .map(|s| s.pattern)
}

/// `kind` 在指定存储里是否属于可 `dismiss` 的一次性警报。
pub fn is_dismissible_in(kind: &str, store: Store) -> bool {
    lookup(kind).is_some_and(|s| s.store == store && s.dismissible())
}

/// 给人看的“可清除信箱警报格式”（由 `CATALOG` 中 `Store::MailDb` 一次性条目算出，
/// 形如 `"mail:<failed|aborted|dir_gone|unknown>:<号>"`），供 `--help` 和 `dismiss` 共用。
pub fn dismissible_mail_display() -> String {
    let states: Vec<&str> = CATALOG
        .iter()
        .filter(|s| s.store == Store::MailDb && s.dismissible())
        .filter_map(|s| s.pattern.strip_prefix("mail:")?.strip_suffix(':'))
        .collect();
    format!("mail:<{}>:<号>", states.join("|"))
}

/// 给人看的“全部可 `dismiss` 的一次性警报类别”摘要，供 `--help` 和 `dismiss` 兜底提示共用。
pub fn dismissible_summary() -> String {
    let mut items: Vec<String> = CATALOG
        .iter()
        .filter(|s| s.dismissible() && s.store != Store::MailDb)
        .map(|s| s.display.to_string())
        .collect();
    if CATALOG
        .iter()
        .any(|s| s.store == Store::MailDb && s.dismissible())
    {
        items.push(dismissible_mail_display());
    }
    match items.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [head @ .., last] => format!("{} 或 {last}", head.join("、")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn catalog_patterns_are_unique_and_lookup_precedence_is_exact_then_longest() {
        let mut seen = HashSet::new();
        for spec in CATALOG {
            assert!(
                seen.insert(spec.pattern),
                "重复登记的警报模式：{}",
                spec.pattern
            );
        }

        let stale = lookup("mail:stale:7").unwrap();
        assert_eq!(stale.pattern, "mail:stale:");
        assert!(!stale.dismissible());

        let failed = lookup("mail:failed:7").unwrap();
        assert_eq!(failed.pattern, "mail:failed:");
        assert!(failed.dismissible());
        assert_eq!(failed.store, Store::MailDb);

        let unknown = lookup("mail:unknown:7").unwrap();
        assert_eq!(unknown.pattern, "mail:unknown:");
        assert!(unknown.dismissible());
        assert_eq!(unknown.store, Store::MailDb);

        // `MailState::TROUBLE_NAMES` + `"unknown"` 与 CATALOG 里的 MailDb 一次性条目完全一致；
        // 非异常状态（new/taken/done）与未登记状态不得匹配成可清除。
        let mail_dismissible: Vec<&str> = CATALOG
            .iter()
            .filter(|s| s.store == Store::MailDb && s.dismissible())
            .map(|s| s.pattern)
            .collect();
        let mut expected: Vec<String> = crate::mail::MailState::TROUBLE_NAMES
            .iter()
            .map(|name| format!("mail:{name}:"))
            .collect();
        expected.push("mail:unknown:".to_string());
        assert_eq!(
            mail_dismissible,
            expected.iter().map(String::as_str).collect::<Vec<_>>()
        );
        for non_alarm in [
            "mail:new:7",
            "mail:taken:7",
            "mail:done:7",
            "mail:mystery:7",
        ] {
            assert!(
                lookup(non_alarm).is_none(),
                "{non_alarm} 不应匹配进 CATALOG：{:?}",
                lookup(non_alarm)
            );
            assert!(!is_dismissible_in(non_alarm, Store::MailDb));
        }

        let cli_dup = lookup("duplicate_machine").unwrap();
        assert_eq!(cli_dup.owner, Owner::Client);
        assert!(!cli_dup.dismissible());

        let srv_dup = lookup("duplicate_machine:abc").unwrap();
        assert_eq!(srv_dup.owner, Owner::Server);
        assert!(srv_dup.dismissible());
        assert_eq!(srv_dup.store, Store::ServerDb);

        let div: Vec<&str> = divergence_kinds().collect();
        assert_eq!(
            div,
            vec![
                DivergenceKind::Rewound.as_str(),
                DivergenceKind::MainConflict.as_str(),
            ]
        );
        assert!(is_divergence(DivergenceKind::Rewound.as_str()));
        assert!(is_divergence(DivergenceKind::MainConflict.as_str()));
        assert!(!is_divergence("apart"));
        assert!(!is_divergence("apart:m1"));

        let auto: Vec<&str> = client_auto_clear_on_sync_success().collect();
        assert!(auto.contains(&"offline"));
        assert!(auto.contains(&"sync"));
        assert!(!auto.contains(&"lands_here_disabled"));
        assert!(!auto.contains(&"role_conflict"));
        for computed in ["lands_here_disabled", "role_conflict"] {
            let spec = lookup(computed).unwrap();
            assert_eq!(spec.store, Store::Computed, "{computed}");
            assert_eq!(spec.clear, ClearPolicy::AutoWhenResolved, "{computed}");
        }

        let summary = dismissible_summary();
        for tok in [
            "cancel_late:*",
            "server_changed",
            "mailbox_reset",
            "machine_changed",
            "duplicate_machine:*",
            "mail:<failed|aborted|dir_gone|unknown>:<号>",
        ] {
            assert!(summary.contains(tok), "summary 缺少 {tok}：{summary}");
        }
    }
}
