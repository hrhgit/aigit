//! aigit-plugin-kit：aigit-plus 几个插件共用的辅助代码，编译进每个插件。
//!
//! 插件之间仍然互不依赖：每个插件是自己的程序，单装、单拿掉都行，和 aigit
//! 只经命令和 JSON 来往。这里只放它们都要写一遍的东西：出错的样子、跑 git、
//! 跑 aigit、命令行的 `-C` 和 `--json`。不依赖内核的代码。

pub mod aigit;
pub mod git;
pub mod out;
pub mod platform;

use serde_json::{Value, json};
use std::fmt::Display;
use std::path::PathBuf;

/// 出错时给人和程序看的东西：一个错误码和一句话。
#[derive(Debug)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        let message = message.into();
        Self { code, message }
    }

    pub fn to_json(&self) -> Value {
        json!({"ok": false, "error": self.code, "message": self.message, "data": null})
    }
}

pub fn err<T>(code: &'static str, message: impl Into<String>) -> Result<T> {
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

/// 提交号、改动号截短给人看。
pub fn short_id(id: &str) -> &str {
    &id[..8.min(id.len())]
}

/// 每个插件命令都有的两个选项，用 `#[command(flatten)]` 放进命令行。
#[derive(clap::Args)]
pub struct Global {
    /// 在这个目录里运行
    #[arg(short = 'C', global = true, value_name = "目录")]
    pub dir: Option<PathBuf>,

    /// 输出 JSON
    #[arg(long, global = true)]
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

    /// 出错了：要 JSON 的打印 JSON，不然把那句话写到标准错误，以 `code` 退出。
    pub fn fail(&self, name: &str, e: &Error, code: i32) -> ! {
        if self.json {
            out::line(e.to_json());
        } else {
            eprintln!("{name}：{}", e.message);
        }
        std::process::exit(code)
    }
}
