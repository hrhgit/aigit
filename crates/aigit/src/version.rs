//! `aigit` 的版本信息与 `--version` / `--version --json` 处理。
//! 内核不依赖 `aigit-plugin-kit`，这里单独维护一份同格式实现。

use serde_json::{Value, json};
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Write};

/// Exit code matching git / `aigit-plugin-kit::out::BROKEN_PIPE` on stdout BrokenPipe.
const BROKEN_PIPE: i32 = 141;

const NAME: &str = env!("CARGO_PKG_NAME");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const COMMIT: &str = env!("AIGIT_BUILD_COMMIT");
const DIRTY: bool = matches!(env!("AIGIT_BUILD_DIRTY").as_bytes(), b"1");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Info<'a> {
    name: &'a str,
    version: &'a str,
    commit: &'a str,
    dirty: bool,
}

impl<'a> Info<'a> {
    const fn current() -> Self {
        Self {
            name: NAME,
            version: VERSION,
            commit: COMMIT,
            dirty: DIRTY,
        }
    }

    fn text(self) -> String {
        if self.dirty {
            format!("{} {} ({}, dirty)", self.name, self.version, self.commit)
        } else {
            format!("{} {} ({})", self.name, self.version, self.commit)
        }
    }

    fn to_json(self) -> Value {
        json!({
            "ok": true,
            "name": self.name,
            "version": self.version,
            "commit": self.commit,
            "dirty": self.dirty,
        })
    }
}

fn parse_args<'a>(args: impl IntoIterator<Item = &'a OsStr>) -> Option<bool> {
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

pub(crate) fn handle() {
    let raw: Vec<OsString> = std::env::args_os().skip(1).collect();
    if let Some(as_json) = parse_args(raw.iter().map(OsString::as_os_str)) {
        let info = Info::current();
        let line = if as_json {
            info.to_json().to_string()
        } else {
            info.text()
        };
        let mut out = std::io::stdout().lock();
        match writeln!(out, "{line}").and_then(|()| out.flush()) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::BrokenPipe => {
                drop(out);
                std::process::exit(BROKEN_PIPE);
            }
            Err(e) => eprintln!("写标准输出出错：{e}"),
        }
        std::process::exit(0);
    }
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
    fn format_matches_spec() {
        let clean = Info {
            name: "aigit",
            version: "0.1.0",
            commit: "abcdef12",
            dirty: false,
        };
        assert_eq!(clean.text(), "aigit 0.1.0 (abcdef12)");
        assert_eq!(
            clean.to_json(),
            json!({"ok": true, "name": "aigit", "version": "0.1.0", "commit": "abcdef12", "dirty": false})
        );

        let dirty = Info {
            dirty: true,
            ..clean
        };
        assert_eq!(dirty.text(), "aigit 0.1.0 (abcdef12, dirty)");
        assert_eq!(dirty.to_json()["dirty"], true);
    }

    #[test]
    fn parse_only_top_level_version() {
        assert_eq!(check(&["--version"]), Some(false));
        assert_eq!(check(&["-V"]), Some(false));
        assert_eq!(check(&["--version", "--json"]), Some(true));
        assert_eq!(check(&["--json", "--version"]), Some(true));
        assert_eq!(check(&["-C", "/tmp", "--version"]), Some(false));

        assert_eq!(check(&[]), None);
        assert_eq!(check(&["--json"]), None);
        assert_eq!(check(&["agent", "--version"]), None);
        assert_eq!(check(&["--json", "agent", "--version"]), None);
        assert_eq!(check(&["--version", "--help"]), None);
        assert_eq!(check(&["-C", "--version"]), None);
    }
}
