//! 信箱信件的统一状态定义与保留期（服务器 `mail.db`、客户端 `state.db`、`mail_cmd`、
//! `dismiss`、`status` 与 `kit::tell` 共用这一份定义）。

/// 已结束的信件保留时长（30 天），超过后两边按同一规则清理。
pub const MAIL_KEEP_SECS: i64 = 30 * 86400;

/// 信箱里一封信的状态（统一采用服务器 `mail.db` 的状态名；本机正在跑即持有口令的 `Taken`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MailState {
    New,
    Taken,
    Done,
    Failed,
    Aborted,
    DirGone,
}

impl MailState {
    pub const ALL: [Self; 6] = [
        Self::New,
        Self::Taken,
        Self::Done,
        Self::Failed,
        Self::Aborted,
        Self::DirGone,
    ];

    pub const ALL_NAMES: [&'static str; 6] =
        ["new", "taken", "done", "failed", "aborted", "dir_gone"];

    pub const TERMINAL_NAMES: [&'static str; 4] = ["done", "failed", "aborted", "dir_gone"];

    pub const TROUBLE_NAMES: [&'static str; 3] = ["failed", "aborted", "dir_gone"];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Taken => "taken",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Aborted => "aborted",
            Self::DirGone => "dir_gone",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "new" => Some(Self::New),
            "taken" => Some(Self::Taken),
            "done" => Some(Self::Done),
            "failed" => Some(Self::Failed),
            "aborted" => Some(Self::Aborted),
            "dir_gone" => Some(Self::DirGone),
            _ => None,
        }
    }

    /// 尚未回报终态（等待取走或正在执行中）。
    pub const fn is_active(self) -> bool {
        matches!(self, Self::New | Self::Taken)
    }

    /// 已结束（正常跑完或异常终态，满足 30 天保留后可清理）。
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Done | Self::Failed | Self::Aborted | Self::DirGone
        )
    }

    /// 异常终态（进入服务器警报、允许 `dismiss`）。
    pub const fn is_trouble(self) -> bool {
        matches!(self, Self::Failed | Self::Aborted | Self::DirGone)
    }

    /// 正常跑完。
    pub const fn is_done(self) -> bool {
        matches!(self, Self::Done)
    }
}
