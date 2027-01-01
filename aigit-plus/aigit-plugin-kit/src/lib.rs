//! aigit-plugin-kit：aigit-plus 几个插件共用的辅助代码，编译进每个插件。
//!
//! 插件之间仍然互不依赖：每个插件是自己的程序，单装、单拿掉都行，和 aigit
//! 只经命令和 JSON 来往。这里只放它们都要写一遍的东西：出错的样子、跑 git、
//! 跑 aigit、命令行的 `-C` 和 `--json`。不依赖内核的代码。

pub mod aigit;
pub mod card;
pub mod center;
#[cfg(feature = "clap")]
pub mod cli;
pub mod daemon;
pub mod fact_store;
pub mod fileclass;
pub mod fix;
pub mod fsutil;
pub mod git;
pub mod glob;
pub mod hash;
pub mod junit;
pub mod log;
pub mod machines;
pub mod notes;
pub mod out;
pub mod owned;
pub mod platform;
pub mod plugin_path;
pub mod registration;

pub mod run_lock;
#[cfg(test)]
mod samples;
pub mod settings;
pub mod snapshot;
pub mod tell;
pub mod test_env;
pub mod util;
pub mod version;
pub mod versioned_json;

#[doc(hidden)]
pub use log::warn as __warn;
pub use util::{format_age, format_duration};

use serde_json::{Value, json};
use std::borrow::Cow;
use std::fmt::Display;
use std::path::PathBuf;

/// 出错时给人和程序看的东西：一个错误码和一句话。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: Cow<'static, str>,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: impl Into<Cow<'static, str>>, message: impl Into<String>) -> Self {
        let code = code.into();
        let message = message.into();
        Self { code, message }
    }

    pub fn is_code(&self, code: &str) -> bool {
        self.code == code
    }

    pub fn to_json(&self) -> Value {
        json!({"ok": false, "error": self.code, "message": self.message, "data": null})
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

pub fn err<T>(code: impl Into<Cow<'static, str>>, message: impl Into<String>) -> Result<T> {
    Err(Error::new(code, message))
}

/// 库的错误变成带 `code` 和它自己那句话的 `Error`。
macro_rules! from_error {
    ($($ty:ty => $code:literal),*) => {$(
        impl From<$ty> for Error {
            fn from(e: $ty) -> Self {
                Self::new($code, e.to_string())
            }
        }
    )*};
}
from_error!(std::io::Error => "io", serde_json::Error => "json");
#[cfg(feature = "sqlite")]
from_error!(rusqlite::Error => "db");

/// 现在的 Unix 秒数。
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// 提交号、改动号截短给人看（最多前 8 个字符，按字符边界切）。
pub fn short_id(id: &str) -> &str {
    match id.char_indices().nth(8) {
        Some((idx, _)) => &id[..idx],
        None => id,
    }
}

/// 每个插件命令都有的两个选项；启用 `clap` 特性时可用 `#[command(flatten)]` 放进命令行。
#[derive(Debug, Default, Clone)]
#[cfg_attr(feature = "clap", derive(clap::Args))]
pub struct Global {
    /// 在这个目录里运行
    #[cfg_attr(feature = "clap", arg(short = 'C', global = true, value_name = "目录"))]
    pub dir: Option<PathBuf>,

    /// 输出 JSON
    #[cfg_attr(feature = "clap", arg(long, global = true))]
    pub json: bool,
}

impl Global {
    /// 在哪个目录里运行：`-C` 给的，不然是当前目录。
    pub fn start(&self) -> Result<PathBuf> {
        Ok(self.dir.clone().map_or_else(std::env::current_dir, Ok)?)
    }

    /// 按 `--json` 打印两样里的一样。
    pub fn say(&self, json: impl Display, text: impl Display) {
        if self.json {
            out::line(json);
        } else {
            out::line(text);
        }
    }

    /// 出错了：记进日志，要 JSON 的打印 JSON，不然把那句话写到标准错误，以 `code` 退出。
    pub fn fail(&self, name: &str, e: &Error, code: i32) -> ! {
        log::failed(e);
        self.exit_error(name, e, code)
    }

    /// 调用方已经按实际严重程度记过，沿用统一的报错格式和退出码。
    pub fn exit_error(&self, name: &str, e: &Error, code: i32) -> ! {
        if self.json {
            out::line(e.to_json());
        } else {
            eprintln!("{name}：{}", e.message);
        }
        std::process::exit(code)
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, Global, short_id};
    use std::path::PathBuf;

    #[test]
    fn short_id_truncates_on_char_boundaries() {
        assert_eq!(short_id(""), "");
        assert_eq!(short_id("abc"), "abc");
        assert_eq!(short_id("12345678"), "12345678");
        assert_eq!(short_id("1234567890abcdef"), "12345678");
        assert_eq!(short_id("中文"), "中文");
        assert_eq!(short_id("一二三四五六七八"), "一二三四五六七八");
        assert_eq!(short_id("一二三四五六七八九十"), "一二三四五六七八");
        assert_eq!(short_id("ab🎉cd中文efgh"), "ab🎉cd中文e");
    }

    #[test]
    fn error_to_json_has_fixed_shape() {
        let e = Error::new("config", "bad value");
        assert_eq!(
            e.to_json(),
            serde_json::json!({"ok": false, "error": "config", "message": "bad value", "data": null})
        );
        assert_eq!(e.clone(), e);
        assert_ne!(e, Error::new("config", "other"));
        assert_eq!(e.to_string(), "bad value");
        let dyn_err: &dyn std::error::Error = &e;
        assert_eq!(dyn_err.to_string(), "bad value");
    }

    #[test]
    fn global_start_uses_dir_or_cwd() {
        let explicit = Global {
            dir: Some(PathBuf::from("/tmp/some-dir")),
            json: true,
        };
        assert_eq!(explicit.start().unwrap(), PathBuf::from("/tmp/some-dir"));

        let fallback = Global::default();
        assert_eq!(fallback.start().unwrap(), std::env::current_dir().unwrap());
    }

    #[cfg(feature = "clap")]
    #[test]
    fn global_flattens_into_clap_parser() {
        use clap::Parser;

        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            global: Global,
        }

        let cli = Cli::try_parse_from(["prog", "-C", "/work/repo", "--json"]).unwrap();
        assert_eq!(cli.global.dir, Some(PathBuf::from("/work/repo")));
        assert!(cli.global.json);
    }
}
