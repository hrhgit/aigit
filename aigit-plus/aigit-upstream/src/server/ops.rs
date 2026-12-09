//! 服务器唯一操作表：支持清单、路由（转发中心或服务器自身处理）、会话把关与每机写锁均由此表算出。

/// 操作由谁处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpRoute {
    /// 原样转发给服务器中心的 `aigit request --stream`。
    Forward,
    /// 由 `aigit-upstream` 服务器端自身处理。
    Server,
}

/// 操作对会话与每机写锁的要求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpSession {
    /// 不要会话，也不拿每机写锁（只读的转发请求与 `info`）。
    None,
    /// 开会话（`hello`）：在内部验完机器后持每机写锁登记并推进会话代数。
    Open,
    /// 要会话（其余全部，包括 `mail`）：入口先拿每机写锁并核对会话。
    Required,
}

/// 服务器支持的单条操作定义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpSpec {
    pub name: &'static str,
    pub route: OpRoute,
    pub session: OpSession,
}

impl OpSpec {
    /// 是否需要在入口核对会话并持每机阻塞写锁。
    pub const fn requires_session(self) -> bool {
        matches!(self.session, OpSession::Required)
    }
}

/// 服务器支持的全部操作（唯一清单）。
pub const OPS: &[OpSpec] = &[
    // 服务器自身操作
    OpSpec {
        name: "info",
        route: OpRoute::Server,
        session: OpSession::None,
    },
    OpSpec {
        name: "hello",
        route: OpRoute::Server,
        session: OpSession::Open,
    },
    OpSpec {
        name: "client_alarms",
        route: OpRoute::Server,
        session: OpSession::Required,
    },
    OpSpec {
        name: "main_in",
        route: OpRoute::Server,
        session: OpSession::Required,
    },
    OpSpec {
        name: "mail",
        route: OpRoute::Server,
        session: OpSession::Required,
    },
    OpSpec {
        name: "mail_take",
        route: OpRoute::Server,
        session: OpSession::Required,
    },
    OpSpec {
        name: "mail_done",
        route: OpRoute::Server,
        session: OpSession::Required,
    },
    // 转发给中心的写操作
    OpSpec {
        name: "publish",
        route: OpRoute::Forward,
        session: OpSession::Required,
    },
    OpSpec {
        name: "close",
        route: OpRoute::Forward,
        session: OpSession::Required,
    },
    OpSpec {
        name: "enqueue",
        route: OpRoute::Forward,
        session: OpSession::Required,
    },
    OpSpec {
        name: "revert",
        route: OpRoute::Forward,
        session: OpSession::Required,
    },
    OpSpec {
        name: "cancel",
        route: OpRoute::Forward,
        session: OpSession::Required,
    },
    // 转发给中心的只读操作
    OpSpec {
        name: "entry",
        route: OpRoute::Forward,
        session: OpSession::None,
    },
    OpSpec {
        name: "show",
        route: OpRoute::Forward,
        session: OpSession::None,
    },
    OpSpec {
        name: "latest",
        route: OpRoute::Forward,
        session: OpSession::None,
    },
    OpSpec {
        name: "events",
        route: OpRoute::Forward,
        session: OpSession::None,
    },
    OpSpec {
        name: "main",
        route: OpRoute::Forward,
        session: OpSession::None,
    },
    OpSpec {
        name: "queue",
        route: OpRoute::Forward,
        session: OpSession::None,
    },
    OpSpec {
        name: "changes",
        route: OpRoute::Forward,
        session: OpSession::None,
    },
    OpSpec {
        name: "status",
        route: OpRoute::Forward,
        session: OpSession::None,
    },
];

/// 按名称查操作定义；不在表里返回 `None`。
pub fn lookup(op: &str) -> Option<&'static OpSpec> {
    OPS.iter().find(|spec| spec.name == op)
}

/// 服务器向客户端声明的支持操作清单。
pub fn supported_ops() -> Vec<&'static str> {
    OPS.iter().map(|spec| spec.name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn ops_table_has_unique_names_and_expected_session_classes() {
        let mut seen = HashSet::new();
        for spec in OPS {
            assert!(seen.insert(spec.name), "重复的操作项：{}", spec.name);
        }
        assert_eq!(supported_ops().len(), OPS.len());
        assert_eq!(
            lookup("info").map(|s| (s.route, s.session)),
            Some((OpRoute::Server, OpSession::None))
        );
        assert_eq!(lookup("hello").map(|s| s.session), Some(OpSession::Open));
        assert_eq!(lookup("mail").map(|s| s.session), Some(OpSession::Required));
        for ro in [
            "entry", "show", "latest", "events", "main", "queue", "changes", "status",
        ] {
            let spec = lookup(ro).expect("只读操作应在表里");
            assert_eq!(spec.route, OpRoute::Forward, "{ro}");
            assert_eq!(spec.session, OpSession::None, "{ro}");
        }
        assert!(lookup("no_such_op").is_none());
    }
}
