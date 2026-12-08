//! 内置规则：读 `git merge-file --diff3` 的结果，把“基础那一段为空、两边各插了几行”的
//! 冲突块解掉，别的冲突块照原样留着。规则只看行，不分语言。

/// 合并结果的一段：两边合得上的文字，或者一个冲突块。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Text(Vec<u8>),
    Hunk {
        ours: Vec<u8>,
        base: Vec<u8>,
        theirs: Vec<u8>,
    },
}

/// 冲突标记风格（`merge.conflictStyle`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictStyle {
    #[default]
    Merge,
    Diff3,
    Zdiff3,
}

/// 冲突块怎么写回文件。
#[derive(Debug, Clone)]
pub struct Style {
    /// 标记的长度（git 给的 `%L`）。
    pub marker: usize,
    /// 冲突标记风格：`merge`、`diff3` 或 `zdiff3`。
    pub conflict_style: ConflictStyle,
    /// 三边的名字：我方、基础、对方。
    pub labels: [String; 3],
}

/// 输入文件末尾的换行状态，用来识别 `git merge-file --diff3` 为缺少末尾换行的
/// 最后一行临时补上的换行符，让 `zdiff3` 裁剪与原生 `git merge-file --zdiff3` 一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EofNewlines {
    pub ours_has_nl: bool,
    pub theirs_has_nl: bool,
    pub ours_ends_cr: bool,
    pub theirs_ends_cr: bool,
}

impl EofNewlines {
    pub fn from_inputs(ours: &[u8], theirs: &[u8]) -> Self {
        Self {
            ours_has_nl: ours.ends_with(b"\n"),
            theirs_has_nl: theirs.ends_with(b"\n"),
            ours_ends_cr: ours.ends_with(b"\r"),
            theirs_ends_cr: theirs.ends_with(b"\r"),
        }
    }
}

/// 用内置规则解的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Solved {
    pub content: Vec<u8>,
    /// 解掉的冲突块。
    pub solved: usize,
    /// 留着的冲突块。
    pub left: usize,
}

/// 把 `marker` 长的 diff3 标记切成几段。标记对不上（文件里本来就有一样长的标记这类）是 `None`。
pub fn parse(merged: &[u8], marker: usize) -> Option<Vec<Part>> {
    #[derive(PartialEq)]
    enum At {
        Text,
        Ours,
        Base,
        Theirs,
    }
    let mut parts = vec![];
    let mut text = vec![];
    let (mut ours, mut base, mut theirs) = (vec![], vec![], vec![]);
    let mut at = At::Text;
    for line in merged.split_inclusive(|b| *b == b'\n') {
        let kind = marker_of(line, marker);
        match (&at, kind) {
            (At::Text, Some(b'<')) => {
                if !text.is_empty() {
                    parts.push(Part::Text(std::mem::take(&mut text)));
                }
                at = At::Ours;
            }
            (At::Ours, Some(b'|')) => at = At::Base,
            (At::Base, Some(b'=')) => at = At::Theirs,
            (At::Theirs, Some(b'>')) => {
                parts.push(Part::Hunk {
                    ours: std::mem::take(&mut ours),
                    base: std::mem::take(&mut base),
                    theirs: std::mem::take(&mut theirs),
                });
                at = At::Text;
            }
            (_, Some(_)) => return None,
            (At::Text, None) => text.extend_from_slice(line),
            (At::Ours, None) => ours.extend_from_slice(line),
            (At::Base, None) => base.extend_from_slice(line),
            (At::Theirs, None) => theirs.extend_from_slice(line),
        }
    }
    if at != At::Text {
        return None;
    }
    if !text.is_empty() {
        parts.push(Part::Text(text));
    }
    Some(parts)
}

/// 为 `git merge-file` 选一个保证不会和三份输入缓冲里任何一行撞上的标记长度。
///
/// `marker_of(line, wide)` 只可能命中以恰好 `wide` 个 `<`/`|`/`=`/`>` 开头
/// （且后接空白或行尾）的行；收集三边里所有不小于基准宽度的此类行长后取第一个空闲值，
/// 既避免 39 字符 `=` 分隔线撞车，也不会被超长分隔线撑爆标记长度。
pub fn safe_marker_size(min_marker: usize, inputs: &[&[u8]]) -> usize {
    let base = min_marker.max(7).saturating_add(32);
    let mut used = std::collections::HashSet::new();
    for buf in inputs {
        for raw in buf.split_inclusive(|b| *b == b'\n') {
            let line = raw.strip_suffix(b"\n").unwrap_or(raw);
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let Some(&c) = line.first() else {
                continue;
            };
            if !matches!(c, b'<' | b'|' | b'=' | b'>') || line.len() < base {
                continue;
            }
            let run = line.iter().take_while(|&&b| b == c).count();
            if run < base {
                continue;
            }
            let rest = &line[run..];
            let collides = match c {
                b'=' => rest.is_empty(),
                _ => rest.is_empty() || rest[0] == b' ',
            };
            if collides {
                used.insert(run);
            }
        }
    }
    let mut wide = base;
    while used.contains(&wide) {
        wide += 1;
    }
    wide
}

/// 这一行是不是 `marker` 长的标记，是哪一种（`<`、`|`、`=`、`>`）。
fn marker_of(line: &[u8], marker: usize) -> Option<u8> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let c = *line.first()?;
    if !matches!(c, b'<' | b'|' | b'=' | b'>') || line.len() < marker {
        return None;
    }
    if !line[..marker].iter().all(|b| *b == c) {
        return None;
    }
    let rest = &line[marker..];
    let ok = match c {
        b'=' => rest.is_empty(),
        _ => rest.is_empty() || rest[0] == b' ',
    };
    ok.then_some(c)
}

/// 解掉两边都是纯插入的冲突块：一样的只留一份，不一样的对方（合进来的那一边）在前、
/// 我方在后。别的冲突块照 `style` 写回去。
pub fn solve(parts: &[Part], style: &Style) -> Solved {
    render(parts, style, true, None)
}

/// 同 [`solve`]，并携带原始输入的末尾换行状态以精确处理末尾块的 `zdiff3` 裁剪。
pub fn solve_with_eof(parts: &[Part], style: &Style, eof: EofNewlines) -> Solved {
    render(parts, style, true, Some(eof))
}

/// 不走内置插入规则，把所有冲突块照 `style` 原样留着标记写回去（基础文件为空或没有上下文时用）。
pub fn keep_conflicts(parts: &[Part], style: &Style) -> Solved {
    render(parts, style, false, None)
}

/// 同 [`keep_conflicts`]，并携带原始输入的末尾换行状态以精确处理末尾块的 `zdiff3` 裁剪。
pub fn keep_conflicts_with_eof(parts: &[Part], style: &Style, eof: EofNewlines) -> Solved {
    render(parts, style, false, Some(eof))
}

fn render(parts: &[Part], style: &Style, solve_inserts: bool, eof: Option<EofNewlines>) -> Solved {
    let eol: &[u8] = if parts.iter().any(has_crlf) {
        b"\r\n"
    } else {
        b"\n"
    };
    let mut content = vec![];
    let (mut solved, mut left) = (0, 0);
    for (idx, part) in parts.iter().enumerate() {
        match part {
            Part::Text(t) => content.extend_from_slice(t),
            Part::Hunk { ours, base, theirs } if solve_inserts && base.is_empty() => {
                solved += 1;
                if ours == theirs || contains_at_end(ours, theirs) {
                    content.extend_from_slice(ours);
                } else if contains_at_end(theirs, ours) {
                    content.extend_from_slice(theirs);
                } else {
                    content.extend_from_slice(theirs);
                    content.extend_from_slice(ours);
                }
            }
            Part::Hunk { ours, base, theirs } => {
                left += 1;
                let hunk_eof = (idx + 1 == parts.len()).then_some(eof).flatten();
                write_hunk(&mut content, ours, base, theirs, style, eol, hunk_eof);
            }
        }
    }
    Solved {
        content,
        solved,
        left,
    }
}

fn write_hunk(
    content: &mut Vec<u8>,
    ours: &[u8],
    base: &[u8],
    theirs: &[u8],
    style: &Style,
    eol: &[u8],
    eof: Option<EofNewlines>,
) {
    let (prefix, ours, theirs, suffix) = if style.conflict_style == ConflictStyle::Zdiff3 {
        trim_zdiff3(ours, theirs, eof)
    } else {
        (&b""[..], ours, theirs, &b""[..])
    };
    let mark = |c: u8, label: &str, out: &mut Vec<u8>| {
        out.extend(std::iter::repeat_n(c, style.marker));
        if !label.is_empty() {
            out.push(b' ');
            out.extend_from_slice(label.as_bytes());
        }
        out.extend_from_slice(eol);
    };
    content.extend_from_slice(prefix);
    mark(b'<', &style.labels[0], content);
    content.extend_from_slice(ours);
    if matches!(
        style.conflict_style,
        ConflictStyle::Diff3 | ConflictStyle::Zdiff3
    ) {
        mark(b'|', &style.labels[1], content);
        content.extend_from_slice(base);
    }
    mark(b'=', "", content);
    content.extend_from_slice(theirs);
    mark(b'>', &style.labels[2], content);
    content.extend_from_slice(suffix);
}

fn strip_synthetic_eol(line: &[u8], has_nl: bool, ends_cr: bool) -> &[u8] {
    if has_nl {
        return line;
    }
    if !ends_cr && let Some(stripped) = line.strip_suffix(b"\r\n") {
        return stripped;
    }
    line.strip_suffix(b"\n").unwrap_or(line)
}

/// `zdiff3`：把 `ours` 和 `theirs` 开头、结尾相同的整行移出冲突块（`base` 留在块里），
/// 和 `git merge-file --zdiff3` 一致；绝不把两侧同时裁空，并在文件末尾块还原临时补上的换行符。
fn trim_zdiff3<'a>(
    ours: &'a [u8],
    theirs: &'a [u8],
    eof: Option<EofNewlines>,
) -> (&'a [u8], &'a [u8], &'a [u8], &'a [u8]) {
    let o_lines: Vec<&[u8]> = ours.split_inclusive(|b| *b == b'\n').collect();
    let t_lines: Vec<&[u8]> = theirs.split_inclusive(|b| *b == b'\n').collect();
    let mut o_cmp = o_lines.clone();
    let mut t_cmp = t_lines.clone();
    if let Some(eof) = eof {
        if let Some(last) = o_cmp.last_mut() {
            *last = strip_synthetic_eol(last, eof.ours_has_nl, eof.ours_ends_cr);
        }
        if let Some(last) = t_cmp.last_mut() {
            *last = strip_synthetic_eol(last, eof.theirs_has_nl, eof.theirs_ends_cr);
        }
    }
    let mut pre = 0;
    while pre < o_cmp.len()
        && pre < t_cmp.len()
        && o_cmp[pre] == t_cmp[pre]
        && o_cmp[pre].ends_with(b"\n")
    {
        pre += 1;
    }
    // 防止把两侧同时裁空（例如无 eof 信息时的纯末尾换行冲突，ours == theirs）。
    if pre == o_cmp.len() && pre == t_cmp.len() && pre > 0 {
        pre -= 1;
    }
    let pre_bytes: usize = o_lines[..pre].iter().map(|l| l.len()).sum();
    let o_rest = &o_cmp[pre..];
    let t_rest = &t_cmp[pre..];
    let mut suf = 0;
    while suf < o_rest.len()
        && suf < t_rest.len()
        && o_rest[o_rest.len() - 1 - suf] == t_rest[t_rest.len() - 1 - suf]
    {
        suf += 1;
    }
    if suf == o_rest.len() && suf == t_rest.len() && suf > 0 {
        suf -= 1;
    }
    let o_suf_raw: usize = o_lines[o_lines.len() - suf..].iter().map(|l| l.len()).sum();
    let t_suf_raw: usize = t_lines[t_lines.len() - suf..].iter().map(|l| l.len()).sum();
    let mut suffix = &ours[ours.len() - o_suf_raw..];
    if suf > 0
        && let Some(eof) = eof
    {
        suffix = strip_synthetic_eol(suffix, eof.ours_has_nl, eof.ours_ends_cr);
    }
    (
        &ours[..pre_bytes],
        &ours[pre_bytes..ours.len() - o_suf_raw],
        &theirs[pre_bytes..theirs.len() - t_suf_raw],
        suffix,
    )
}

/// `short` 是 `long` 开头或结尾的整几行：两边插了同样的几行，一边又多插了几行。
fn contains_at_end(long: &[u8], short: &[u8]) -> bool {
    if short.is_empty() || short.len() >= long.len() || !short.ends_with(b"\n") {
        return false;
    }
    let at_start = long.starts_with(short);
    let at_end = long.ends_with(short) && long[..long.len() - short.len()].ends_with(b"\n");
    at_start || at_end
}

fn has_crlf(part: &Part) -> bool {
    let crlf = |b: &[u8]| b.windows(2).any(|w| w == b"\r\n");
    match part {
        Part::Text(t) => crlf(t),
        Part::Hunk { ours, base, theirs } => crlf(ours) || crlf(base) || crlf(theirs),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(conflict_style: ConflictStyle) -> Style {
        Style {
            marker: 7,
            conflict_style,
            labels: ["A".into(), "O".into(), "B".into()],
        }
    }

    const M: usize = 40;

    fn hunk(ours: &str, base: &str, theirs: &str) -> String {
        let m = |c: char| c.to_string().repeat(M);
        format!(
            "{} ours\n{ours}{} base\n{base}{}\n{theirs}{} theirs\n",
            m('<'),
            m('|'),
            m('='),
            m('>')
        )
    }

    #[test]
    fn both_inserted_keeps_theirs_then_ours() {
        let merged = format!("a\n{}b\n", hunk("X\n", "", "Y\n"));
        let parts = parse(merged.as_bytes(), M).unwrap();
        let s = solve(&parts, &style(ConflictStyle::Merge));
        assert_eq!(String::from_utf8(s.content).unwrap(), "a\nY\nX\nb\n");
        assert_eq!((s.solved, s.left), (1, 0));
    }

    #[test]
    fn same_insert_kept_once() {
        let merged = hunk("X\n", "", "X\n");
        let s = solve(
            &parse(merged.as_bytes(), M).unwrap(),
            &style(ConflictStyle::Merge),
        );
        assert_eq!(String::from_utf8(s.content).unwrap(), "X\n");
    }

    #[test]
    fn one_insert_inside_the_other_kept_once() {
        for (ours, theirs, want) in [
            ("X\n", "X\nY\n", "X\nY\n"),
            ("Y\nX\n", "X\n", "Y\nX\n"),
            ("X\n", "Y\nX\nZ\n", "Y\nX\nZ\nX\n"),
            ("X\n", "XX\n", "XX\nX\n"),
        ] {
            let merged = hunk(ours, "", theirs);
            let s = solve(
                &parse(merged.as_bytes(), M).unwrap(),
                &style(ConflictStyle::Merge),
            );
            assert_eq!(
                String::from_utf8(s.content).unwrap(),
                want,
                "{ours:?} {theirs:?}"
            );
        }
    }

    #[test]
    fn changed_lines_stay_in_conflict() {
        let merged = format!("{}{}", hunk("X\n", "", "Y\n"), hunk("1\n", "0\n", "2\n"));
        let parts = parse(merged.as_bytes(), M).unwrap();
        let s = solve(&parts, &style(ConflictStyle::Merge));
        let text = String::from_utf8(s.content).unwrap();
        assert_eq!(text, "Y\nX\n<<<<<<< A\n1\n=======\n2\n>>>>>>> B\n");
        assert_eq!((s.solved, s.left), (1, 1));
        let s = solve(&parts, &style(ConflictStyle::Diff3));
        let text = String::from_utf8(s.content).unwrap();
        assert!(text.contains("||||||| O\n0\n"), "{text}");
    }

    #[test]
    fn zdiff3_pulls_common_prefix_and_suffix_outside_markers() {
        let merged = format!(
            "top\n{}end\n",
            hunk("pre\nours\nsuf\n", "old1\nold2\n", "pre\ntheirs\nsuf\n")
        );
        let parts = parse(merged.as_bytes(), M).unwrap();
        let s = solve(&parts, &style(ConflictStyle::Zdiff3));
        assert_eq!(
            String::from_utf8(s.content).unwrap(),
            "top\npre\n<<<<<<< A\nours\n||||||| O\nold1\nold2\n=======\ntheirs\n>>>>>>> B\nsuf\nend\n"
        );
    }

    #[test]
    fn zdiff3_never_empties_both_sides_on_identical_hunk() {
        // 无 eof 信息时，ours == theirs（例如 git --diff3 补了换行后的末尾换行冲突）
        // 也不得把两侧同时裁成空。
        let merged = format!("a\n{}", hunk("foo\n", "old\n", "foo\n"));
        let parts = parse(merged.as_bytes(), M).unwrap();
        let s = solve(&parts, &style(ConflictStyle::Zdiff3));
        assert_eq!(
            String::from_utf8(s.content).unwrap(),
            "a\n<<<<<<< A\nfoo\n||||||| O\nold\n=======\nfoo\n>>>>>>> B\n"
        );
    }

    #[test]
    fn safe_marker_size_skips_colliding_input_banners() {
        let eq39 = format!("{}\n", "=".repeat(39));
        let eq40 = format!("{}\n", "=".repeat(40));
        let lt41 = format!("{} label\n", "<".repeat(41));
        let huge = format!("{}\n", "=".repeat(5000));
        assert_eq!(safe_marker_size(7, &[b"plain\n"]), 39);
        assert_eq!(safe_marker_size(7, &[eq39.as_bytes()]), 40);
        assert_eq!(
            safe_marker_size(
                7,
                &[
                    eq39.as_bytes(),
                    eq40.as_bytes(),
                    lt41.as_bytes(),
                    huge.as_bytes()
                ]
            ),
            42
        );
    }

    #[test]
    fn short_markers_in_the_file_are_text() {
        let merged = "<<<<<<< not ours\n=======\n";
        let parts = parse(merged.as_bytes(), M).unwrap();
        assert_eq!(parts, vec![Part::Text(merged.as_bytes().to_vec())]);
        assert!(parse(format!("{}\n", "<".repeat(M)).as_bytes(), M).is_none());
    }

    #[test]
    fn crlf_markers() {
        let merged = hunk("1\r\n", "0\r\n", "2\r\n");
        let s = solve(
            &parse(merged.as_bytes(), M).unwrap(),
            &style(ConflictStyle::Merge),
        );
        assert!(s.content.starts_with(b"<<<<<<< A\r\n"));
    }

    #[test]
    fn keep_conflicts_leaves_empty_base_hunk_marked() {
        let merged = hunk("{\n  \"a\": 1\n}\n", "", "{\n  \"b\": 2\n}\n");
        let parts = parse(merged.as_bytes(), M).unwrap();
        let s = keep_conflicts(&parts, &style(ConflictStyle::Merge));
        assert_eq!((s.solved, s.left), (0, 1));
        assert_eq!(
            String::from_utf8(s.content).unwrap(),
            "<<<<<<< A\n{\n  \"a\": 1\n}\n=======\n{\n  \"b\": 2\n}\n>>>>>>> B\n"
        );
        let s3 = keep_conflicts(&parts, &style(ConflictStyle::Diff3));
        assert_eq!((s3.solved, s3.left), (0, 1));
        assert!(
            String::from_utf8(s3.content)
                .unwrap()
                .contains("||||||| O\n=======\n")
        );
    }
}
