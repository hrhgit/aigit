//! 文件的提纲：文档的标题，代码里顶格写的定义。拆分任务和“撞在哪一段”都用它。

/// 顶格、但不是定义的开头：收尾的括号、注释、引用。
const NOT_DEFS: [&str; 14] = [
    "}", ")", "]", "//", "/*", "*", "#", "--", ";", "use ", "import ", "from ", "package ", "@",
];

/// 这一行算不算提纲的一项。`next` 是下一行（reStructuredText 的标题下面画线）。
pub fn is_item(line: &str, next: Option<&str>, doc: bool) -> bool {
    if doc {
        let t = line.trim_end();
        if t.starts_with('#') && t.trim_start_matches('#').starts_with(' ') {
            return true; // Markdown
        }
        if t.starts_with('=') && t.trim_start_matches('=').starts_with(' ') {
            return true; // AsciiDoc
        }
        let underline = next.map(str::trim_end).unwrap_or("");
        return !t.is_empty()
            && !t.starts_with(' ')
            && underline.len() >= 3
            && underline.chars().all(|c| "=-~^".contains(c));
    }
    let Some(first) = line.chars().next() else {
        return false;
    };
    !first.is_whitespace() && !NOT_DEFS.iter().any(|p| line.starts_with(p))
}

/// 提纲：（第几行，从 1 数，这一行的文字）。
pub fn outline(text: &str, doc: bool) -> Vec<(usize, String)> {
    let lines: Vec<&str> = text.lines().collect();
    lines
        .iter()
        .enumerate()
        .filter(|(i, l)| is_item(l, lines.get(i + 1).copied(), doc))
        .map(|(i, l)| (i + 1, shorten(l)))
        .collect()
}

/// 太长的一行截短，提纲和段落名只要认得出。
pub fn shorten(line: &str) -> String {
    let t = line.trim_end();
    if t.chars().count() <= 80 {
        t.to_string()
    } else {
        format!("{}…", t.chars().take(80).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_and_doc_items() {
        let code = "use x;\n\npub fn a() {\n    1\n}\n\n#[test]\nfn b() {}\n// c\nstruct S;\n";
        let items: Vec<String> = outline(code, false).into_iter().map(|(_, t)| t).collect();
        assert_eq!(items, ["pub fn a() {", "fn b() {}", "struct S;"]);
        let doc = "# T\n\ntext\n## S\nTitle\n=====\n= A\n";
        let items: Vec<usize> = outline(doc, true).into_iter().map(|(n, _)| n).collect();
        assert_eq!(items, [1, 4, 5, 7]);
    }
}
