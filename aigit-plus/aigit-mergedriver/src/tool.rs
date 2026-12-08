//! 懂语法的外部合并工具（比如 Mergiraf）：配置了就先交给它。
//!
//! 配置 `aigit-mergedriver.tool` 是一行命令，按空白分成参数，不经过 shell；参数里的
//! `%O %A %B %L %P %S %X %Y` 和 git 的合并驱动一样换成文件和名字，`%%` 是一个 `%`。
//! 工具照 git 合并驱动的约定做：结果写进 `%A`，退出码 0 表示合好了。

use std::path::Path;
use std::process::{Command, Stdio};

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

/// 把配置的命令拆成参数，换掉占位符。
pub fn argv(template: &str, a: &Args) -> Vec<String> {
    template
        .split_whitespace()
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
    template
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string()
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
}
