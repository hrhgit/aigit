//! 为兼容旧格式保留的过渡逻辑全部集中在这一个文件里（C4）。
//!
//! 每条过渡逻辑都注明了删除条件；达到删除条件时整块删掉即可，不牵动主逻辑。

use crate::imp;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// 1. 旧 `aigit.cow*` 配置键（cowfix2 前）
// 删除条件：所有工作树均已迁到 `aigit-readfs.*`（`cowfix3` 后连续两个稳定版）即可删除。
// ---------------------------------------------------------------------------

/// 把 git 配置里的规范键名（已小写）映射为内部短字段名；同时承接旧 `aigit.cow*` 键。
pub(crate) fn normalize_config_key(lower_key: &str) -> Option<&'static str> {
    match lower_key {
        "aigit-readfs.store" | "aigit.cowstore" => Some("store"),
        "aigit-readfs.layer" | "aigit.cowlayer" => Some("layer"),
        "aigit-readfs.layerid" | "aigit.cowlayerid" => Some("layerid"),
        "aigit-readfs.pruneexpire" | "aigit.cowpruneexpire" => Some("pruneexpire"),
        "aigit-readfs.autoprune" | "aigit.cowautoprune" => Some("autoprune"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 2. 旧 `aigit.followCommand` 里内嵌的 `--layer <路径>`（cowfix3 前）
// 删除条件：旧 `cow init` 只写 `followCommand`、未写 `aigit-readfs.layer` 的工作树全部失效后删除。
// ---------------------------------------------------------------------------

/// 从旧格式 `aigit.followCommand` 中提取 `--layer <路径>` 或 `--layer=<路径>`。
pub(crate) fn parse_follow_command_layer(cmd: &str) -> Option<PathBuf> {
    let tokens = split_shell_words(cmd);
    let mut it = tokens.into_iter();
    while let Some(tok) = it.next() {
        if tok == "--layer" {
            let next = it.next()?;
            return (!next.is_empty()).then(|| PathBuf::from(next));
        }
        if let Some(rest) = tok.strip_prefix("--layer=") {
            return (!rest.is_empty()).then(|| PathBuf::from(rest));
        }
    }
    None
}

fn split_shell_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                for ch in chars.by_ref() {
                    if ch == '\'' {
                        break;
                    }
                    cur.push(ch);
                }
            }
            '"' => {
                in_word = true;
                while let Some(ch) = chars.next() {
                    if ch == '"' {
                        break;
                    }
                    if ch == '\\'
                        && let Some(&next) = chars.peek()
                        && matches!(next, '"' | '\\' | '$' | '`' | '\n')
                    {
                        cur.push(chars.next().unwrap());
                        continue;
                    }
                    cur.push(ch);
                }
            }
            '\\' => {
                in_word = true;
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            c if c.is_ascii_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            _ => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    words
}

// ---------------------------------------------------------------------------
// 3. 旧单行 `<layer>/control`（cowfix2 前只写控制套接字原始路径，不含 JSON 身份）
// 删除条件：所有旧守护进程重启升级后即可删除。
// ---------------------------------------------------------------------------

/// 尝试按旧格式（单行原始套接字路径）解析 `<layer>/control` 字节内容。
pub(crate) fn parse_legacy_control_line(bytes: &[u8]) -> Option<PathBuf> {
    let trimmed = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if trimmed.is_empty() || trimmed.starts_with(b"{") {
        return None;
    }
    Some(imp::path_from_bytes(trimmed))
}

// ---------------------------------------------------------------------------
// 4. 旧 `$TMPDIR/aigit-readfs-<uid>/<fnv(layer)>.ctl` 回退路径（cowfix2 前）
// 删除条件：所有使用旧版默认控制套接字路径的守护退出后即可删除。
// ---------------------------------------------------------------------------

/// 旧版按层路径 FNV 哈希命名的控制套接字路径。
pub(crate) fn legacy_control_socket(base: &Path, layer: &Path) -> PathBuf {
    base.join(format!("{:016x}.ctl", fnv1a_path(layer)))
}

fn fnv1a_path(path: &Path) -> u64 {
    aigit_plugin_kit::util::fnv1a64(&imp::path_bytes(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_current_and_legacy_config_keys() {
        assert_eq!(normalize_config_key("aigit-readfs.store"), Some("store"));
        assert_eq!(normalize_config_key("aigit.cowstore"), Some("store"));
        assert_eq!(
            normalize_config_key("aigit-readfs.layerid"),
            Some("layerid")
        );
        assert_eq!(normalize_config_key("aigit.cowlayerid"), Some("layerid"));
        assert_eq!(normalize_config_key("aigit-readfs.unknown"), None);
    }

    #[test]
    fn parses_legacy_follow_command_layer_with_quotes_and_spaces() {
        let cmd = "'/usr/bin/aigit-readfs' cow follow --layer '/tmp/dir with space/l' --store /s";
        assert_eq!(
            parse_follow_command_layer(cmd),
            Some(PathBuf::from("/tmp/dir with space/l"))
        );
        let eq = "aigit readfs cow follow --layer=/tmp/a";
        assert_eq!(
            parse_follow_command_layer(eq),
            Some(PathBuf::from("/tmp/a"))
        );
        assert_eq!(parse_follow_command_layer("aigit readfs cow follow"), None);
    }

    #[test]
    fn parses_legacy_control_line_only_for_non_json() {
        assert_eq!(
            parse_legacy_control_line(b"/tmp/old.ctl\n"),
            Some(PathBuf::from("/tmp/old.ctl"))
        );
        assert_eq!(parse_legacy_control_line(b"{\"socket\":\"/a\"}\n"), None);
        assert_eq!(parse_legacy_control_line(b""), None);
    }

    #[test]
    fn legacy_control_socket_pins_pre_migration_fnv_hashes() {
        assert_eq!(fnv1a_path(Path::new("")), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a_path(Path::new("/a/b")), 0x363e_289c_b38e_e0cc);
        assert_eq!(fnv1a_path(Path::new("/tmp/layer-1")), 0x0aee_9ad2_7835_0f17);
        assert_eq!(
            legacy_control_socket(Path::new("/tmp/base"), Path::new("/tmp/layer-1")),
            PathBuf::from("/tmp/base/0aee9ad278350f17.ctl")
        );
    }
}
