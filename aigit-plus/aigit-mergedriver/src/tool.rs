//! 懂语法的外部合并工具（比如 Mergiraf）：配置了就先交给它。
//!
//! 配置 `merge.aigit-mergedriver.tool` 是一行命令，按空白分成参数（带空格的路径或参数可用
//! 单引号、双引号或 `\ ` 括起/转义），不经过 shell；参数里的 `%O %A %B %L %P %S %X %Y`
//! 和 git 的合并驱动一样换成文件和名字，`%%` 是一个 `%`。
//! 工具照 git 合并驱动的约定做：结果写进 `%A`，退出码 0 表示合好了。

use crate::git::Repo;
use crate::{NAME, Result};
use std::path::Path;
use std::process::{Command, Stdio};

/// 过渡兼容：旧配置键 `aigit-mergedriver.tool`（不在 `merge.*` 下，不进内核 `merge_rules` 指纹）。
/// 删除条件：既有仓库全部迁至 `merge.aigit-mergedriver.tool` 后（最早下个大版本或 2027-06）整段移除。
const LEGACY_CONFIG_KEY: &str = "aigit-mergedriver.tool";

/// 解析出的外部工具配置（命令模板与生效的配置键名）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfiguredTool {
    pub command: String,
    pub key: String,
}

/// 外部工具的正式配置键：`merge.aigit-mergedriver.tool`。
/// 放在 `merge.*` 节内，使内核的 `merge_rules` 指纹自然涵盖它（改工具立刻失效缓存，多机核对也能检出差异）。
pub fn config_key() -> String {
    format!("merge.{NAME}.tool")
}

/// 用于 `git config --get-regexp` 的键正则片段（含新键与过渡兼容旧键，集中于此一处）。
pub(crate) fn config_key_pattern() -> String {
    format!(
        "merge\\.{NAME}\\.tool|{}",
        LEGACY_CONFIG_KEY.replace('.', "\\.")
    )
}

/// 从按配置生效顺序排列的 `(key, value)` 中解析外部工具：新键优先（显式设为空串视为禁用，
/// 不回退旧键），未配置新键时过渡回退到旧键 `aigit-mergedriver.tool`。
pub fn resolve_from_pairs(pairs: &[(String, String)]) -> Option<ConfiguredTool> {
    let new_key = config_key();
    let mut new_val: Option<&str> = None;
    let mut legacy_val: Option<&str> = None;
    for (k, v) in pairs {
        if k == &new_key {
            new_val = Some(v.as_str());
        } else if k == LEGACY_CONFIG_KEY {
            legacy_val = Some(v.as_str());
        }
    }
    if let Some(raw) = new_val {
        let trimmed = raw.trim();
        return (!trimmed.is_empty()).then(|| ConfiguredTool {
            command: trimmed.to_string(),
            key: new_key,
        });
    }
    if let Some(raw) = legacy_val {
        let trimmed = raw.trim();
        return (!trimmed.is_empty()).then(|| ConfiguredTool {
            command: trimmed.to_string(),
            key: LEGACY_CONFIG_KEY.to_string(),
        });
    }
    None
}

/// 从仓库 git 配置读取生效的外部工具（新键优先，兼容旧键）。
pub fn read_config(repo: &Repo) -> Result<Option<ConfiguredTool>> {
    let pattern = format!("^({})$", config_key_pattern());
    let pairs = repo.config_regexp(&pattern)?;
    Ok(resolve_from_pairs(&pairs))
}

/// git 给驱动的那几样。
#[derive(Debug, Clone)]
pub struct Args {
    pub base: String,
    pub ours: String,
    pub theirs: String,
    pub marker: usize,
    pub path: String,
    /// 基础、我方、对方的名字，git 2.44 起才给。
    pub labels: [String; 3],
}

/// 按空白拆成参数，支持单引号、双引号与转义空白/引号；保留 Windows 路径里的普通反斜杠。
pub fn split_words(template: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            Some('"') => match c {
                '"' => quote = None,
                '\\' if matches!(chars.peek(), Some('"' | '\\')) => {
                    cur.push(chars.next().unwrap());
                }
                _ => cur.push(c),
            },
            Some(_) => unreachable!(),
            None => match c {
                c if c.is_whitespace() => {
                    if in_word {
                        words.push(std::mem::take(&mut cur));
                        in_word = false;
                    }
                }
                '\'' | '"' => {
                    quote = Some(c);
                    in_word = true;
                }
                '\\' if chars
                    .peek()
                    .is_some_and(|n| n.is_whitespace() || matches!(n, '\'' | '"' | '\\')) =>
                {
                    cur.push(chars.next().unwrap());
                    in_word = true;
                }
                _ => {
                    cur.push(c);
                    in_word = true;
                }
            },
        }
    }
    if in_word {
        words.push(cur);
    }
    words
}

/// 把配置的命令拆成参数，换掉占位符。
pub fn argv(template: &str, a: &Args) -> Vec<String> {
    split_words(template)
        .into_iter()
        .map(|word| {
            let mut out = String::new();
            let mut chars = word.chars();
            while let Some(c) = chars.next() {
                if c != '%' {
                    out.push(c);
                    continue;
                }
                match chars.next() {
                    Some('O') => out.push_str(&a.base),
                    Some('A') => out.push_str(&a.ours),
                    Some('B') => out.push_str(&a.theirs),
                    Some('L') => out.push_str(&a.marker.to_string()),
                    Some('P') => out.push_str(&a.path),
                    Some('S') => out.push_str(&a.labels[0]),
                    Some('X') => out.push_str(&a.labels[1]),
                    Some('Y') => out.push_str(&a.labels[2]),
                    Some('%') => out.push('%'),
                    Some(other) => {
                        out.push('%');
                        out.push(other);
                    }
                    None => out.push('%'),
                }
            }
            out
        })
        .collect()
}

/// 运行工具，给出结果和它说的话。结果是 `merged`（合好了，结果在 `%A` 里）、`failed`
/// （还有冲突、出错、被杀掉）或 `missing`（找不到这个程序）。
///
/// 它的输出不往外传：内核的合并（`git merge-tree`）把驱动的标准输出当成自己的输出读，
/// 多一行就读错了。
pub fn run(template: &str, a: &Args, cwd: &Path) -> (&'static str, String) {
    let words = argv(template, a);
    let Some((program, rest)) = words.split_first() else {
        return ("missing", String::new());
    };
    let out = Command::new(program)
        .args(rest)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    match out {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => ("missing", String::new()),
        Err(e) => ("failed", e.to_string()),
        Ok(o) if o.status.success() => ("merged", String::new()),
        Ok(o) => {
            let said = format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            ("failed", said.trim().chars().take(500).collect())
        }
    }
}

/// 工具的名字：命令的第一个词。
pub fn name(template: &str) -> String {
    split_words(template).into_iter().next().unwrap_or_default()
}

/// 当前配置的工具程序是否找得到（在 `PATH` 上，或指定路径已存在）。
pub fn is_available(template: &str, cwd: &Path) -> bool {
    let prog = name(template);
    if prog.is_empty() {
        return false;
    }
    let candidates = |base: &str| -> Vec<String> {
        let mut out = vec![base.to_string()];
        if !std::env::consts::EXE_SUFFIX.is_empty() && Path::new(base).extension().is_none() {
            if let Ok(exts) = std::env::var("PATHEXT") {
                for ext in exts.split(';').filter(|e| !e.is_empty()) {
                    out.push(format!("{base}{ext}"));
                }
            } else {
                out.push(format!("{base}{}", std::env::consts::EXE_SUFFIX));
            }
        }
        out
    };
    let p = Path::new(&prog);
    if prog.contains(['/', '\\']) || p.is_absolute() {
        let base = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        let base_s = base.to_string_lossy();
        return candidates(&base_s)
            .into_iter()
            .any(|c| Path::new(&c).is_file());
    }
    candidates(&prog)
        .into_iter()
        .any(|c| aigit_plugin_kit::platform::on_path(&c).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders() {
        let a = Args {
            base: "o".into(),
            ours: "a".into(),
            theirs: "b".into(),
            marker: 7,
            path: "dir/my file.py".into(),
            labels: ["base".into(), "HEAD".into(), "main".into()],
        };
        let v = argv(
            "t merge --git %O %A %B -l %L -p %P -s %S -x %X -y %Y 100%% %Q",
            &a,
        );
        assert_eq!(
            v,
            [
                "t",
                "merge",
                "--git",
                "o",
                "a",
                "b",
                "-l",
                "7",
                "-p",
                "dir/my file.py",
                "-s",
                "base",
                "-x",
                "HEAD",
                "-y",
                "main",
                "100%",
                "%Q"
            ]
        );
    }

    #[test]
    fn quoted_paths_and_args_preserve_spaces_and_windows_backslashes() {
        let a = Args {
            base: "o".into(),
            ours: "a".into(),
            theirs: "b".into(),
            marker: 7,
            path: "my dir/file.rs".into(),
            labels: ["base".into(), "HEAD".into(), "main".into()],
        };
        let win = r#""C:\Program Files\Mergiraf\mergiraf.exe" merge --flag "hello \"world\"" %O %A %B -p "%P""#;
        assert_eq!(
            argv(win, &a),
            [
                r"C:\Program Files\Mergiraf\mergiraf.exe",
                "merge",
                "--flag",
                r#"hello "world""#,
                "o",
                "a",
                "b",
                "-p",
                "my dir/file.rs",
            ]
        );
        assert_eq!(name(win), r"C:\Program Files\Mergiraf\mergiraf.exe");

        let unix = r"'/opt/my tools/merge.sh' --arg 'a b' /tmp/with\ space/bin %O";
        assert_eq!(
            argv(unix, &a),
            [
                "/opt/my tools/merge.sh",
                "--arg",
                "a b",
                "/tmp/with space/bin",
                "o",
            ]
        );
        assert_eq!(name(unix), "/opt/my tools/merge.sh");

        let unquoted_win = r"C:\tools\mergiraf.exe %O";
        assert_eq!(argv(unquoted_win, &a), [r"C:\tools\mergiraf.exe", "o"]);
    }
}
