//! 随包宿主的身份和原生包布局。顺序属于 `hosts --json` 约定。

use serde::Serialize;

macro_rules! bundled_hosts {
    ($($variant:ident => ($id:literal, $project:literal, $pattern:expr),)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
        pub enum Bundled {
            $(#[serde(rename = $id)] $variant,)+
        }

        impl Bundled {
            pub const ALL: [Self; [$($id),+].len()] = [$(Self::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $id,)+ }
            }

            pub fn adapter(self) -> &'static str {
                "aigit-agent-hook"
            }

            pub fn supports_project(self) -> bool {
                match self { $(Self::$variant => $project,)+ }
            }

            /// 识别原生配置位置，文件归属另查工作目录自己的清单。
            pub fn generated_pattern(self) -> Option<&'static str> {
                match self { $(Self::$variant => $pattern,)+ }
            }
        }
    };
}

bundled_hosts! {
 Claude => ("claude",true, Some(".claude/settings.json")),
 Codex => ("codex",false,None),
 Agy => ("agy",true,Some(".agents/plugins/aigit-agent/")),
 Dsh => ("dsh",false,None),
}
impl Bundled {
    pub fn named(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|h| h.as_str() == id)
    }
}
