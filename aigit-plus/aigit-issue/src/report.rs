//! 整理成可以发给别的项目的一份。只打印，不发送：先给人看，由人决定发不发。

use crate::{issue::Issue, store::Repo};
use aigit_plugin_kit::{aigit, platform};
use std::process::Command;

pub fn render(repo: &Repo, issue: &Issue, full: bool) -> String {
    let version = |cmd: &mut Command| {
        cmd.output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .unwrap_or_else(|| "未知".into())
    };
    let aigit = version(aigit::command(&repo.start).arg("--version"));
    let git = version(Command::new(platform::git_program()).arg("--version"));
    let clean = |text: &str| if full { text.into() } else { strip(text) };
    format!(
        "# {}\n\n{}\n\n**环境：** {aigit}，{git}，{} {}\n",
        clean(&issue.title),
        clean(&issue.body),
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
}

/// 去掉代码块和看得出的绝对路径。认不全，所以发之前仍要人看一遍。
fn strip(text: &str) -> String {
    let mut out: Vec<String> = vec![];
    let mut code = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            if !code {
                out.push("（代码已略去）".into());
            }
            code = !code;
        } else if !code {
            out.push(hide_paths(line));
        }
    }
    out.join("\n")
}

fn hide_paths(line: &str) -> String {
    let stops = |c: char| c.is_whitespace() || "`\"'()（），。；、<>|".contains(c);
    let mut out = String::new();
    let mut rest = line;
    while !rest.is_empty() {
        let end = rest.find(stops).unwrap_or(rest.len());
        let (word, tail) = rest.split_at(end);
        out += if is_path(word) { "<路径>" } else { word };
        let step = tail.chars().next().map_or(0, char::len_utf8);
        out += &tail[..step];
        rest = &tail[step..];
    }
    out
}

fn is_path(word: &str) -> bool {
    let bytes = word.as_bytes();
    let drive = bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let rooted = word.starts_with('/') && word[1..].contains('/');
    rooted
        || word.starts_with("~/")
        || word.starts_with("\\\\")
        || (drive && matches!(bytes[2], b'\\' | b'/'))
}

#[cfg(test)]
mod tests {
    use super::strip;

    #[test]
    fn code_and_absolute_paths_are_left_out() {
        let text = "在 `/home/me/x/y` 和 C:\\work\\a 里，docs/a.md 也有，1/2 不算。\n```sh\nsecret\n```\n完了";
        assert_eq!(
            strip(text),
            "在 `<路径>` 和 <路径> 里，docs/a.md 也有，1/2 不算。\n（代码已略去）\n完了"
        );
    }
}
