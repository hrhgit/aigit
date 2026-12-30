//! 统一的版本号信息与 `--version` / `--version --json` 处理。
//!
//! 插件入口在 `main()` 开头加一行：
//! `aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));`

use serde_json::{Value, json};
use std::ffi::{OsStr, OsString};

/// 打包和安装时传入的提交号前 8 位（平时编译为 `"unknown"`）。
pub const COMMIT: &str = env!("AIGIT_BUILD_COMMIT");
/// 打包和安装时，工作区是否有已跟踪文件的未提交改动。
pub const DIRTY: bool = matches!(env!("AIGIT_BUILD_DIRTY").as_bytes(), b"1");

/// 单个程序的版本信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub commit: &'a str,
    pub dirty: bool,
}

impl<'a> Info<'a> {
    /// 当前编译产物的版本信息（提交号与脏状态来自编译期）。
    pub const fn current(name: &'a str, version: &'a str) -> Self {
        Self {
            name,
            version,
            commit: COMMIT,
            dirty: DIRTY,
        }
    }

    /// 给人看的格式：`<程序名> <版本> (<提交号前 8 位>[, dirty])`。
    pub fn text(self) -> String {
        if self.dirty {
            format!("{} {} ({}, dirty)", self.name, self.version, self.commit)
        } else {
            format!("{} {} ({})", self.name, self.version, self.commit)
        }
    }

    /// 给程序看的 JSON：`{"ok": true, "name", "version", "commit", "dirty"}`。
    pub fn to_json(self) -> Value {
        json!({
            "ok": true,
            "name": self.name,
            "version": self.version,
            "commit": self.commit,
            "dirty": self.dirty,
        })
    }
}

/// 命令行参数是否只是顶层 `--version` / `-V`（可带 `--json` 与 `-C <目录>`）。
/// 返回 `Some(true)` 表示输出 JSON，`Some(false)` 表示输出文本，`None` 表示不是查版本。
pub fn parse_args<'a>(args: impl IntoIterator<Item = &'a OsStr>) -> Option<bool> {
    let mut wants_version = false;
    let mut wants_json = false;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg == "--version" || arg == "-V" {
            wants_version = true;
        } else if arg == "--json" {
            wants_json = true;
        } else if arg == "-C" {
            iter.next()?;
        } else if arg
            .to_str()
            .is_some_and(|s| s.starts_with("-C") && s.len() > 2)
        {
            // `-C<dir>` / `-C=<dir>`
        } else {
            return None;
        }
    }
    wants_version.then_some(wants_json)
}

/// 每个插件 `main` 的第一行：先让自己的标准输入输出不交给自己起的程序
/// （[`crate::platform::keep_std_handles`]），再看命令行是不是在问 `--version` / `-V`
/// （可带 `--json`）：是就打印版本并退出 0，否则接上日志（[`crate::log`]）继续执行。
pub fn handle(name: &str, version: &str) {
    crate::platform::keep_std_handles();
    let raw: Vec<OsString> = std::env::args_os().skip(1).collect();
    if let Some(as_json) = parse_args(raw.iter().map(OsString::as_os_str)) {
        let info = Info::current(name, version);
        if as_json {
            crate::out::line(info.to_json());
        } else {
            crate::out::line(info.text());
        }
        std::process::exit(0);
    }
    crate::log::begin(name, &raw);
}

#[cfg(test)]
mod tests {
    use super::{Info, parse_args};
    use serde_json::json;
    use std::ffi::OsStr;

    fn check(list: &[&str]) -> Option<bool> {
        parse_args(list.iter().map(OsStr::new))
    }

    #[test]
    fn format_text_and_json() {
        let clean = Info {
            name: "aigit-bigfile",
            version: "0.2.3",
            commit: "1a2b3c4d",
            dirty: false,
        };
        assert_eq!(clean.text(), "aigit-bigfile 0.2.3 (1a2b3c4d)");
        assert_eq!(
            clean.to_json(),
            json!({"ok": true, "name": "aigit-bigfile", "version": "0.2.3", "commit": "1a2b3c4d", "dirty": false})
        );

        let dirty = Info {
            dirty: true,
            ..clean
        };
        assert_eq!(dirty.text(), "aigit-bigfile 0.2.3 (1a2b3c4d, dirty)");
        assert_eq!(dirty.to_json()["dirty"], true);

        let unknown = Info {
            commit: "unknown",
            dirty: false,
            ..clean
        };
        assert_eq!(unknown.text(), "aigit-bigfile 0.2.3 (unknown)");
    }

    #[test]
    fn parse_top_level_version_flags_only() {
        assert_eq!(check(&["--version"]), Some(false));
        assert_eq!(check(&["-V"]), Some(false));
        assert_eq!(check(&["--version", "--json"]), Some(true));
        assert_eq!(check(&["--json", "--version"]), Some(true));
        assert_eq!(check(&["-V", "--json"]), Some(true));
        assert_eq!(check(&["--json", "-V"]), Some(true));
        assert_eq!(check(&["-C", "/tmp/repo", "--version"]), Some(false));
        assert_eq!(
            check(&["-C", "/tmp/repo", "--json", "--version"]),
            Some(true)
        );
        assert_eq!(check(&["-C/tmp/repo", "--version"]), Some(false));

        assert_eq!(check(&[]), None);
        assert_eq!(check(&["--json"]), None);
        assert_eq!(check(&["-C"]), None);
        assert_eq!(check(&["-C", "--version"]), None);
        assert_eq!(check(&["--version", "--help"]), None);
        assert_eq!(check(&["--version", "--unknown"]), None);
        assert_eq!(check(&["tell", "--version", "deadbeef"]), None);
        assert_eq!(check(&["driver", "--version", "a", "b", "c"]), None);
        assert_eq!(check(&["status", "--version"]), None);
    }
}
