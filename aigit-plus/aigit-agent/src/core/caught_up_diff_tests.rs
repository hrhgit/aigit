use super::*;

#[test]
fn headings_skip_code_and_name_each_once() {
    let text = "# Top\n\n## 送话\nline\n```\n# not a heading\n```\nmore\n## 说什么\nx\n";
    let at = |start| Hunk {
        start,
        len: 1,
        removed: 1,
    };
    assert_eq!(headings(text, &[at(4), at(8)]), vec!["送话"]);
    assert_eq!(headings(text, &[at(4), at(10)]), vec!["送话", "说什么"]);
    assert_eq!(headings(text, &[at(1)]), vec!["Top"]);
    let many: Vec<Hunk> = (1..=6).map(at).collect();
    assert!(where_text(&many, &[]).ends_with("另外 2 处"));
    assert_eq!(
        where_text(
            &[
                Hunk {
                    start: 3,
                    len: 1,
                    removed: 1,
                },
                Hunk {
                    start: 11,
                    len: 2,
                    removed: 0,
                },
            ],
            &[]
        ),
        "第 3 行、第 11–12 行"
    );
}

#[test]
fn diff_failure_reports_error() {
    let tmp =
        std::env::temp_dir().join(format!("aigit-agent-caught-up-err-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    assert!(
        std::process::Command::new("git")
            .current_dir(&tmp)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    let place = Place::dummy(tmp.clone());
    let err = caught_up_spots(
        &place,
        "1111111111111111111111111111111111111111",
        "3333333333333333333333333333333333333333",
        &["a.txt".into()],
    )
    .unwrap_err();
    assert!(err.contains("算不出主干带来了什么"), "{err}");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn apply_step_shifts_earlier_hunks_and_unions_disjoint_and_overlapping_edits() {
    let mut spot = FileSpot {
        text: "第 18 行".into(),
        hunks: vec![FileHunk {
            start: 18,
            len: 1,
            removed: 1,
            heading: None,
        }],
    };
    let insert_top = StepSpot {
        spot: FileSpot {
            text: "第 1–5 行".into(),
            hunks: vec![FileHunk {
                start: 1,
                len: 5,
                removed: 0,
                heading: None,
            }],
        },
        edits: vec![kit_git::DiffHunk {
            old_start: 0,
            old_count: 0,
            new_start: 1,
            new_count: 5,
        }],
    };
    spot.apply_step(&insert_top);
    assert_eq!(spot.text, "第 1–5 行、第 23 行");
    assert_eq!(spot.hunks.len(), 2);
    assert_eq!((spot.hunks[0].start, spot.hunks[0].len), (1, 5));
    assert_eq!((spot.hunks[1].start, spot.hunks[1].len), (23, 1));

    // Deleting 3 lines before line 23 shifts line 23 back to line 20.
    let del_before = StepSpot {
        spot: FileSpot {
            text: "第 4 行后删了 3 行".into(),
            hunks: vec![FileHunk {
                start: 4,
                len: 0,
                removed: 3,
                heading: None,
            }],
        },
        edits: vec![kit_git::DiffHunk {
            old_start: 5,
            old_count: 3,
            new_start: 4,
            new_count: 0,
        }],
    };
    spot.apply_step(&del_before);
    assert_eq!(spot.text, "第 1–4 行、第 4 行后删了 3 行、第 20 行");
}
