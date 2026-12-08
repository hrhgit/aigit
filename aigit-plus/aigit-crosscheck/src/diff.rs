//! 读 `git diff -U0` 的输出：每个文件加了哪些行（带新的行号）、删了哪些行。

/// 一个文件的改动。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    /// 新加的文件。
    pub added_file: bool,
    /// 删掉的文件（删了的文件 `path` 是旧路径）。
    pub deleted_file: bool,
    /// 新写的行：行号（新的那一边）和内容。
    pub added: Vec<(u32, String)>,
    /// 删掉的行。
    pub removed: Vec<String>,
    /// 删掉的行在旧的那一边的行号，和 `removed` 一一对应。
    pub removed_no: Vec<u32>,
}

/// 把 diff 文本拆成每个文件的改动。
pub fn parse(text: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let mut new_line = 0u32;
    let mut old_line = 0u32;
    let mut in_hunk = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            files.push(FileDiff {
                path: path_from_header(rest),
                ..Default::default()
            });
            in_hunk = false;
            continue;
        }
        let Some(f) = files.last_mut() else { continue };
        if !in_hunk {
            if line.starts_with("new file mode") {
                f.added_file = true;
            } else if line.starts_with("deleted file mode") {
                f.deleted_file = true;
            } else if let Some(p) = line
                .strip_prefix("+++ ")
                .or_else(|| line.strip_prefix("--- "))
                && p != "/dev/null"
            {
                f.path = strip_side(&unquote(p)).to_string();
            }
        }
        if let Some(h) = line.strip_prefix("@@ ") {
            in_hunk = true;
            new_line = hunk_start(h, '+');
            old_line = hunk_start(h, '-');
            continue;
        }
        if !in_hunk {
            continue;
        }
        if let Some(t) = line.strip_prefix('+') {
            f.added.push((new_line, t.to_string()));
            new_line += 1;
        } else if let Some(t) = line.strip_prefix('-') {
            f.removed.push(t.to_string());
            f.removed_no.push(old_line);
            old_line += 1;
        }
    }
    files
}

/// `@@ -a,b +c,d @@` 里的 `a`（`side` 是 `-`）或 `c`（`side` 是 `+`）。
fn hunk_start(h: &str, side: char) -> u32 {
    h.split_whitespace()
        .find_map(|p| p.strip_prefix(side))
        .and_then(|p| p.split(',').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// `diff --git a/x b/x`：先按两边一样的路径猜，`---`/`+++` 行会再改准。
fn path_from_header(rest: &str) -> String {
    let rest = unquote(rest);
    let half = rest.len() / 2;
    if rest.is_char_boundary(half) {
        let (a, b) = rest.split_at(half);
        if let (Some(a), Some(b)) = (a.strip_prefix("a/"), b.strip_prefix(" b/"))
            && a == b
        {
            return a.to_string();
        }
    }
    strip_side(rest.rsplit(" b/").next().unwrap_or(&rest)).to_string()
}

fn strip_side(p: &str) -> &str {
    p.strip_prefix("a/")
        .or_else(|| p.strip_prefix("b/"))
        .unwrap_or(p)
}

/// git 给特殊字符的路径加了引号时去掉引号（只处理常见的转义）。
fn unquote(p: &str) -> String {
    let p = p.trim_end_matches('\t');
    let Some(inner) = p.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return p.to_string();
    };
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some(o) => out.push(o),
            None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_added_and_removed_lines() {
        let text = "diff --git a/src/a.rs b/src/a.rs\nindex 1..2 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -3 +3,2 @@\n-old\n+new1\n+new2\n@@ -10,0 +11 @@ x\n+tail\ndiff --git a/n.txt b/n.txt\nnew file mode 100644\n--- /dev/null\n+++ b/n.txt\n@@ -0,0 +1 @@\n+hi\ndiff --git a/gone.txt b/gone.txt\ndeleted file mode 100644\n--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n";
        let f = parse(text);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].path, "src/a.rs");
        assert_eq!(
            f[0].added,
            vec![
                (3, "new1".to_string()),
                (4, "new2".to_string()),
                (11, "tail".to_string())
            ]
        );
        assert_eq!(f[0].removed, vec!["old".to_string()]);
        assert_eq!(f[0].removed_no, vec![3]);
        assert_eq!(f[2].removed_no, vec![1]);
        assert!(f[1].added_file && f[1].path == "n.txt");
        assert!(f[2].deleted_file && f[2].path == "gone.txt");
    }
}
