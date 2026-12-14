//! 随包宿主的身份和原生包布局。顺序属于 `hosts --json` 约定。

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Bundled {
    Claude,
    Codex,
    Agy,
    Dsh,
}

impl Bundled {
    pub const ALL: [Self; 4] = [Self::Claude, Self::Codex, Self::Agy, Self::Dsh];
    pub const BUILTINS: [Self; 2] = [Self::Agy, Self::Dsh];

    pub fn adapter(self) -> Option<&'static str> {
        match self {
            Self::Claude => Some("aigit-agent-claude"),
            Self::Codex => Some("aigit-agent-codex"),
            Self::Agy | Self::Dsh => None,
        }
    }

    pub fn named(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|h| h.as_str() == id)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Dsh => "dsh",
        }
    }

    pub fn supports_project(self) -> bool {
        matches!(self, Self::Claude | Self::Agy)
    }

    /// 识别原生配置位置，文件归属另查工作目录自己的清单。
    pub fn generated_pattern(self) -> Option<&'static str> {
        match self {
            Self::Claude => Some(".claude/settings.json"),
            Self::Agy => Some(".agents/plugins/aigit-agent/"),
            Self::Codex | Self::Dsh => None,
        }
    }

    pub fn manifest_rel(self) -> &'static str {
        match self {
            Self::Claude => ".claude-plugin/plugin.json",
            Self::Codex => ".codex-plugin/plugin.json",
            Self::Agy => "plugin.json",
            Self::Dsh => "package.json",
        }
    }
}
