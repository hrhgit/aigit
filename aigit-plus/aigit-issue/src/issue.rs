//! 一个问题一个文件：开头几行 `字段: 值`，后面是正文。写法见 `docs/issues/README.md`。

use serde::Serialize;

pub const OPEN: &str = "open";
/// 不写 `kind` 就是故障。
pub const BUG: &str = "bug";
pub const NEED: &str = "need";
pub const STATUSES: [&str; 4] = [OPEN, "fixed", "wontfix", "duplicate"];

#[derive(Debug, Clone, Serialize)]
pub struct Issue {
    /// 文件名去掉 `.md`。
    pub name: String,
    pub path: String,
    pub status: String,
    pub kind: String,
    pub area: String,
    pub seen: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    pub title: String,
    pub body: String,
}

impl Issue {
    pub fn is_open(&self) -> bool {
        self.status == OPEN
    }

    pub fn parse(name: &str, path: &str, text: &str) -> Result<Self, String> {
        let text = text.replace("\r\n", "\n");
        let (head, rest) = split(&text).ok_or("开头要有 --- 包起来的字段")?;
        let all = |key: &str| -> Vec<String> {
            head.lines()
                .filter_map(|line| line.split_once(':'))
                .filter(|(k, _)| k.trim() == key)
                .map(|(_, v)| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .collect()
        };
        let one = |key: &str| all(key).into_iter().next();
        let status = one("status").ok_or("没写 status")?;
        if !STATUSES.contains(&status.as_str()) {
            return Err(format!(
                "status 要是 {} 中的一个，现在是 {status}",
                STATUSES.join("、")
            ));
        }
        let kind = one("kind").unwrap_or_else(|| BUG.into());
        if ![BUG, NEED].contains(&kind.as_str()) {
            return Err(format!("kind 要是 {BUG} 或 {NEED}，现在是 {kind}"));
        }
        let (title, body) = rest
            .trim_start()
            .strip_prefix("# ")
            .map(|t| t.split_once('\n').unwrap_or((t, "")))
            .ok_or("字段后面要有一行 # 标题")?;
        Ok(Self {
            name: name.into(),
            path: path.into(),
            status,
            kind,
            area: one("area").ok_or("没写 area")?,
            seen: all("seen"),
            old: one("old"),
            title: title.trim().into(),
            body: body.trim().into(),
        })
    }
}

/// 开头的字段和其余部分。
fn split(text: &str) -> Option<(&str, &str)> {
    text.strip_prefix("---\n")?.split_once("\n---\n")
}

pub struct Draft<'a> {
    pub kind: &'a str,
    pub area: &'a str,
    pub seen: &'a str,
    pub title: &'a str,
    /// 段落名和内容，空的不写。
    pub parts: &'a [(&'a str, &'a str)],
}

pub fn render(draft: &Draft) -> String {
    // 故障不写这一行，和早先的文件一个样。
    let kind = match draft.kind {
        BUG => String::new(),
        kind => format!("kind: {kind}\n"),
    };
    let mut text = format!(
        "---\nstatus: {OPEN}\n{kind}area: {}\nseen: {}\n---\n\n# {}\n",
        draft.area, draft.seen, draft.title
    );
    for (name, said) in draft.parts {
        if !said.trim().is_empty() {
            text += &format!("\n**{name}：** {}\n", said.trim());
        }
    }
    text
}

/// 又碰到一次：在最后一行 `seen` 后面加一行，别的原样留着。
pub fn add_seen(text: &str, seen: &str) -> Option<String> {
    edit_head(text, |lines| {
        let at = lines
            .iter()
            .rposition(|line| line.starts_with("seen:"))
            .map_or(lines.len(), |i| i + 1);
        lines.insert(at, format!("seen: {seen}"));
    })
}

/// 改状态，并在文末写一句怎么处理的。
pub fn close(text: &str, status: &str, how: &str) -> Option<String> {
    let text = edit_head(text, |lines| {
        for line in lines.iter_mut().filter(|l| l.starts_with("status:")) {
            *line = format!("status: {status}");
        }
    })?;
    Some(format!(
        "{}\n\n**处理：** {}\n",
        text.trim_end(),
        how.trim()
    ))
}

fn edit_head(text: &str, change: impl FnOnce(&mut Vec<String>)) -> Option<String> {
    let text = text.replace("\r\n", "\n");
    let (head, rest) = split(&text)?;
    let mut lines = head.lines().map(str::to_string).collect();
    change(&mut lines);
    Some(format!("---\n{}\n---\n{rest}", lines.join("\n")))
}

/// 相近的几条，最像的在前：同一块还没解决的，或者用词差不多的。只供人和 agent 判断。
pub fn similar<'a>(all: &'a [Issue], name: &str, title: &str, area: &str) -> Vec<&'a Issue> {
    let mine = words(&format!("{name} {title}"));
    let mut hits: Vec<(usize, &Issue)> = all
        .iter()
        .filter_map(|other| {
            let theirs = words(&format!("{} {}", other.name, other.title));
            let shared = mine.iter().filter(|w| theirs.contains(*w)).count();
            let close = shared * 10 >= mine.len().min(theirs.len()).max(1) * 3;
            let same_area = other.is_open() && other.area == area;
            (close || same_area).then_some((shared, other))
        })
        .collect();
    hits.sort_by_key(|(shared, _)| std::cmp::Reverse(*shared));
    hits.into_iter().take(5).map(|(_, issue)| issue).collect()
}

/// 英文按词，中文按相邻两个字。
fn words(text: &str) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    let lower = text.to_lowercase();
    for run in lower.split(|c: char| !c.is_alphanumeric()) {
        let (ascii, wide): (Vec<char>, Vec<char>) = run.chars().partition(char::is_ascii);
        if ascii.len() >= 3 && !ascii.iter().all(char::is_ascii_digit) {
            out.insert(ascii.into_iter().collect());
        }
        out.extend(wide.windows(2).map(|pair| pair.iter().collect()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "---\nstatus: open\narea: disk\nseen: 2026-12-01 a c1\nold: 7\n---\n\n# 清理偶尔失败\n\n**现象：** 多出一圈。\n";

    #[test]
    fn edits_touch_only_their_own_lines() {
        let seen = add_seen(TEXT, "2026-12-02 b c2").unwrap();
        assert_eq!(
            seen,
            TEXT.replace("a c1\n", "a c1\nseen: 2026-12-02 b c2\n")
        );
        let done = close(&seen, "fixed", "补了锁").unwrap();
        let read = Issue::parse("x", "x.md", &done).unwrap();
        assert_eq!((read.status.as_str(), read.seen.len()), ("fixed", 2));
        assert_eq!(read.old.as_deref(), Some("7"));
        assert!(read.body.starts_with("**现象：** 多出一圈。"));
        assert!(read.body.ends_with("**处理：** 补了锁"));
    }

    #[test]
    fn broken_files_say_what_is_missing() {
        for (text, why) in [
            ("# 没有字段\n", "---"),
            ("---\nstatus: done\narea: a\n---\n\n# t\n", "status"),
            ("---\nstatus: open\n---\n\n# t\n", "area"),
            (
                "---\nstatus: open\nkind: wish\narea: a\n---\n\n# t\n",
                "kind",
            ),
            ("---\nstatus: open\narea: a\n---\n\n没有标题\n", "标题"),
        ] {
            let said = Issue::parse("x", "x.md", text).unwrap_err();
            assert!(said.contains(why), "{said}");
        }
    }

    #[test]
    fn similar_finds_the_same_thing_said_differently() {
        let of = |name: &str, area: &str, title: &str, status: &str| Issue {
            name: name.into(),
            path: String::new(),
            status: status.into(),
            kind: BUG.into(),
            area: area.into(),
            seen: vec![],
            old: None,
            title: title.into(),
            body: String::new(),
        };
        let all = [
            of("a-other", "web", "网页打不开", OPEN),
            of("a-flake", "disk", "清理交接的测试偶尔失败", "fixed"),
            of("a-slow", "message", "连续发消息很慢", OPEN),
        ];
        let names = |found: Vec<&Issue>| found.iter().map(|i| i.name.clone()).collect::<Vec<_>>();
        assert_eq!(
            names(similar(&all, "x", "清理测试偶尔失败", "core")),
            ["a-flake"]
        );
        assert_eq!(names(similar(&all, "x", "别的事", "message")), ["a-slow"]);
        assert!(similar(&all, "x", "毫不相干", "core").is_empty());
    }
}
