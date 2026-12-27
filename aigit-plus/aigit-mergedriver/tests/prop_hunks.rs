//! 合并驱动按块合并的属性测试（B24）。
//!
//! 依赖的公开纯计算函数：`aigit_mergedriver::hunks::{Part, Style, parse, solve}`。

use crate::common;

use aigit_mergedriver::hunks::{ConflictStyle, Part, Style, parse, solve};
use proptest::prelude::*;

/// `short` 是 `long` 开头或结尾的整几行（按整行比，不按字节比）。
fn contains_at_edge(long: &[u8], short: &[u8]) -> bool {
    let (long, short) = (lines(long), lines(short));
    !short.is_empty()
        && short.len() < long.len()
        && (long.starts_with(&short) || long.ends_with(&short))
}

fn lines(b: &[u8]) -> Vec<&[u8]> {
    b.split_inclusive(|c| *c == b'\n').collect()
}

const MARKER: usize = 40;

fn safe_line() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-zA-Z0-9_.,:;()\\- ]{1,24}".prop_map(|s| format!("{s}\n")),
        // 含短假冲突标记的行：必须当作普通正文保留，不能误解析为冲突块。
        Just("<<<<<<< fake\n".to_string()),
        Just("=======\n".to_string()),
        Just(">>>>>>> fake\n".to_string()),
        Just("||||||| fake\n".to_string()),
    ]
}

fn lines_block(min: usize, max: usize) -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(safe_line(), min..=max)
}

#[derive(Clone, Debug)]
enum Segment {
    Text(Vec<String>),
    /// base 为空：两边在同一位置各插几行（相同 / 一方前缀 / 一方后缀 / 各自独立）。
    EmptyBase {
        ours: Vec<String>,
        theirs: Vec<String>,
        relation: u8,
    },
    /// base 非空：两边改了同一段既有内容，必须保留冲突块。
    NonEmptyBase {
        ours: Vec<String>,
        base: Vec<String>,
        theirs: Vec<String>,
    },
}

fn arb_segment() -> impl Strategy<Value = Segment> {
    prop_oneof![
        lines_block(1, 3).prop_map(Segment::Text),
        (lines_block(1, 3), lines_block(1, 3), 0u8..4).prop_map(|(ours, theirs, relation)| {
            Segment::EmptyBase {
                ours,
                theirs,
                relation,
            }
        }),
        (lines_block(1, 2), lines_block(1, 2), lines_block(1, 2))
            .prop_map(|(ours, base, theirs)| Segment::NonEmptyBase { ours, base, theirs }),
    ]
}

fn render_diff3(segs: &[Segment], crlf: bool) -> (Vec<u8>, usize, usize) {
    let eol = if crlf { "\r\n" } else { "\n" };
    let fix = |lines: &[String]| -> String {
        lines
            .iter()
            .map(|l| l.replace('\n', eol))
            .collect::<String>()
    };
    let mk = |c: char| c.to_string().repeat(MARKER);
    let mut out = String::new();
    let mut empty_hunks = 0usize;
    let mut non_empty_hunks = 0usize;
    for seg in segs {
        match seg {
            Segment::Text(lines) => out.push_str(&fix(lines)),
            Segment::EmptyBase {
                ours,
                theirs,
                relation,
            } => {
                empty_hunks += 1;
                let (o, t) = match relation {
                    0 => (ours.clone(), ours.clone()), // 相同插入
                    1 => {
                        let mut long = ours.clone();
                        long.extend(theirs.iter().cloned());
                        (long, ours.clone()) // theirs 是 ours 的整行前缀
                    }
                    2 => {
                        let mut long = ours.clone();
                        long.extend(theirs.iter().cloned());
                        (theirs.clone(), long) // ours 是 theirs 的整行后缀
                    }
                    _ => (ours.clone(), theirs.clone()),
                };
                out.push_str(&format!(
                    "{} ours{eol}{}{} base{eol}{}{eol}{}{} theirs{eol}",
                    mk('<'),
                    fix(&o),
                    mk('|'),
                    mk('='),
                    fix(&t),
                    mk('>'),
                ));
            }
            Segment::NonEmptyBase { ours, base, theirs } => {
                non_empty_hunks += 1;
                out.push_str(&format!(
                    "{} ours{eol}{}{} base{eol}{}{}{eol}{}{} theirs{eol}",
                    mk('<'),
                    fix(ours),
                    mk('|'),
                    fix(base),
                    mk('='),
                    fix(theirs),
                    mk('>'),
                ));
            }
        }
    }
    (out.into_bytes(), empty_hunks, non_empty_hunks)
}

/// B24 的全部不变量，属性测试和固定用例共用。
fn check_b24(
    segs: &[Segment],
    crlf: bool,
    style_idx: u8,
    out_marker: usize,
) -> Result<(), TestCaseError> {
    let conflict_style = match style_idx {
        0 => ConflictStyle::Merge,
        1 => ConflictStyle::Diff3,
        _ => ConflictStyle::Zdiff3,
    };
    let (merged, empty_hunks, non_empty_hunks) = render_diff3(segs, crlf);
    let parts = parse(&merged, MARKER).expect("valid diff3 must parse");

    // 统计 parse 出的块数必须与构造一致。
    let parsed_empty = parts
        .iter()
        .filter(|p| matches!(p, Part::Hunk { base, .. } if base.is_empty()))
        .count();
    let parsed_non_empty = parts
        .iter()
        .filter(|p| matches!(p, Part::Hunk { base, .. } if !base.is_empty()))
        .count();
    prop_assert_eq!(parsed_empty, empty_hunks);
    prop_assert_eq!(parsed_non_empty, non_empty_hunks);

    let style = Style {
        marker: out_marker,
        conflict_style,
        labels: ["OURS".into(), "BASE".into(), "THEIRS".into()],
    };
    let solved = solve(&parts, &style);
    prop_assert_eq!(solved.solved, empty_hunks);
    prop_assert_eq!(solved.left, non_empty_hunks);

    let text = String::from_utf8(solved.content.clone()).unwrap();
    let out_open = format!("{} OURS", "<".repeat(out_marker));
    let out_base = format!("{} BASE", "|".repeat(out_marker));
    let out_close = format!("{} THEIRS", ">".repeat(out_marker));

    prop_assert_eq!(text.matches(&out_open).count(), non_empty_hunks);
    prop_assert_eq!(text.matches(&out_close).count(), non_empty_hunks);
    let expect_base = matches!(conflict_style, ConflictStyle::Diff3 | ConflictStyle::Zdiff3);
    prop_assert_eq!(
        text.matches(&out_base).count(),
        if expect_base { non_empty_hunks } else { 0 }
    );

    if non_empty_hunks > 0 && crlf {
        let expected_open = format!("{out_open}\r\n");
        prop_assert!(text.contains(&expected_open));
    }

    // 单独验证每个空 base 块的局部规则：不丢行、无重复、theirs 在前。
    for part in &parts {
        if let Part::Hunk { ours, base, theirs } = part
            && base.is_empty()
        {
            let one = solve(std::slice::from_ref(part), &style);
            prop_assert_eq!((one.solved, one.left), (1, 0));
            if ours == theirs || contains_at_edge(ours, theirs) {
                prop_assert_eq!(&one.content, ours);
            } else if contains_at_edge(theirs, ours) {
                prop_assert_eq!(&one.content, theirs);
            } else {
                let mut expected = theirs.clone();
                expected.extend_from_slice(ours);
                prop_assert_eq!(
                    &one.content,
                    &expected,
                    "independent empty-base inserts must keep theirs followed by ours"
                );
            }
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(common::proptest_config(64, 256))]

    // B24：合并驱动按块合并（来源：未提交改动 aigit-mergedriver/src/hunks.rs + W-20261207-002）。
    // 不变量：
    // 1. 合法 diff3 输出（即使正文含短假标记）可无损 parse；
    // 2. solved 精确等于空 base 块数，left 精确等于非空 base 块数；
    // 3. 空 base 块解出时：相同只留一份；前缀/后缀包含只留长的一方；其余 theirs 在前、ours 在后；
    // 4. 所有纯插入行都不会丢失；无非空块时结果中无长冲突标记；CRLF 行尾在输出标记中保持一致。
    #[test]
    fn b24_hunks_parse_and_solve_invariants(
        segs in prop::collection::vec(arb_segment(), 1..=6),
        crlf in any::<bool>(),
        style_idx in 0u8..3,
        out_marker in 7usize..=12,
    ) {
        check_b24(&segs, crlf, style_idx, out_marker)?;
    }
}

/// b24 曾经撞上的输入：ours 是一行假结束标记，theirs 是 `e`。按字节比，
/// `">>>>>>> fake\n"` 以 `"e\n"` 结尾；按整行比，两边各自独立，theirs 在前。
#[test]
fn b24_fake_marker_line_is_not_a_whole_line_suffix() {
    let segs = [Segment::EmptyBase {
        ours: vec![">>>>>>> fake\n".to_string()],
        theirs: vec!["e\n".to_string()],
        relation: 3,
    }];
    check_b24(&segs, false, 0, 7).unwrap();
}
