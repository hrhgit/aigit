//! 插件共用的命令行解析：支持 `-C <目录>`、`--json`，并在参数错误且带了 `--json`
//! 时按固定 JSON 错误格式输出并以退出码 2 退出。

use clap::Parser;
use serde_json::json;
use std::ffi::OsStr;

/// 扫描命令行参数（不含程序名），判断在排除 `no_json_subcmds` 之后是否要求 `--json` 输出。
/// 正确跳过 `-C <目录>` / `-C<目录>` 的目录参数（避免把目录名误当成子命令或 `--json`），
/// 遇到 `--` 停止扫描。
pub fn wants_json_in_args<I, S>(args: I, no_json_subcmds: &[&str]) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut iter = args.into_iter();
    let mut saw_json = false;
    let mut subcmd: Option<String> = None;
    while let Some(arg) = iter.next() {
        let a = arg.as_ref();
        if a == "--" {
            break;
        }
        if a == "--json" {
            saw_json = true;
            continue;
        }
        if a == "-C" {
            let _ = iter.next();
            continue;
        }
        let s = a.to_string_lossy();
        if s.starts_with("-C") {
            continue;
        }
        if subcmd.is_none() && !s.starts_with('-') {
            subcmd = Some(s.into_owned());
        }
    }
    saw_json
        && !subcmd
            .as_deref()
            .is_some_and(|cmd| no_json_subcmds.contains(&cmd))
}

/// 解析命令行：遇到 `--help` / `--version` 原样退出；参数错误时若带了 `--json` 且不是
/// `no_json_subcmds` 里的子命令，打印统一 JSON `usage` 错误并以退出码 2 退出。
pub fn parse<T: Parser>(no_json_subcmds: &[&str]) -> T {
    match T::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            if matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                e.exit();
            }
            if wants_json_in_args(std::env::args_os().skip(1), no_json_subcmds) {
                crate::out::line(json!({
                    "ok": false,
                    "error": "usage",
                    "message": e.to_string().trim(),
                    "data": null,
                }));
                std::process::exit(2);
            }
            e.exit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::wants_json_in_args;

    const NO_JSON: &[&str] = &["pre-land", "on-event", "_daemon", "serve"];

    #[test]
    fn skips_c_dir_and_handles_no_json_subcmds_and_double_dash() {
        assert!(wants_json_in_args(["--json", "--bad"], NO_JSON));
        assert!(!wants_json_in_args(["--bad"], NO_JSON));
        // 目录名恰好叫 serve 时，-C serve 不能被误当成 serve 子命令。
        assert!(wants_json_in_args(
            ["-C", "serve", "--json", "--bad"],
            NO_JSON
        ));
        assert!(wants_json_in_args(["-Cserve", "--json", "--bad"], NO_JSON));
        // 真正的 serve 子命令仍排除 JSON。
        assert!(!wants_json_in_args(
            ["-C", "/tmp/repo", "serve", "--json", "--bad"],
            NO_JSON
        ));
        assert!(!wants_json_in_args(["pre-land", "--json"], NO_JSON));
        // -C 后紧跟的 `--json` 是目录名，不算 --json 开关。
        assert!(!wants_json_in_args(["-C", "--json", "--bad"], NO_JSON));
        // `--` 之后的 `--json` 是透传参数，不算本命令的 --json 开关。
        assert!(!wants_json_in_args(["at", "c1", "--", "--json"], NO_JSON));
        assert!(wants_json_in_args(
            ["at", "c1", "--json", "--", "status"],
            NO_JSON
        ));
    }
}
