//! 随包宿主的身份和原生包布局。顺序属于 `hosts --json` 约定。

use aigit_plugin_kit::platform;
use serde::Serialize;
use std::path::PathBuf;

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
                match self { $(Self::$variant => concat!("aigit-agent-", $id),)+ }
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

include!(concat!(env!("OUT_DIR"), "/bundled.rs"));

impl Bundled {
    /// Find the adapter next to the stable launcher or the running program.
    /// Setup candidates and matcher queries share this lookup.
    pub fn program(self) -> Result<PathBuf, String> {
        let name = self.adapter();
        let executable = platform::plugin_launcher()
            .map(Ok)
            .unwrap_or_else(platform::invoked_exe)
            .map_err(|error| error.to_string())?;
        let directory = executable
            .parent()
            .ok_or_else(|| "无法定位 aigit-agent 程序目录".to_string())?;
        platform::find_in_dir(directory, name)
            .ok_or_else(|| format!("随包适配器 {name} 缺失，请恢复该程序"))
    }

    pub fn named(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|h| h.as_str() == id)
    }
}
