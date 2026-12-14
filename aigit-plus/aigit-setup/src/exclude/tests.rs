use super::*;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

struct TmpRepo(PathBuf);

impl TmpRepo {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aigit-setup-exclude-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(
            Command::new("git")
                .current_dir(&dir)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        Self(dir)
    }
}

impl Drop for TmpRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn roots() -> Vec<String> {
    vec![
        ".claude/settings.json".to_string(),
        ".agents/plugins/aigit-agent/".to_string(),
    ]
}

#[test]
fn apply_writes_exact_lines_preserves_user_lines_and_removes_only_own_block() {
    let tmp = TmpRepo::new("basic");
    let g = Git::discover(&tmp.0, false).unwrap();
    let ex = exclude_path(&g);
    fs::write(&ex, "# user header\n*.log\n.claude/\n").unwrap();

    // `.claude/` 已由用户整棵忽略：只加 agy 的精确行。
    let (changed, plan) = apply(&g, Some(&tmp.0), &roots()).unwrap();
    assert!(changed);
    assert!(plan.protect.is_empty() && plan.held.is_none());
    let text = fs::read_to_string(&ex).unwrap();
    assert!(text.contains("*.log\n.claude/\n"), "{text}");
    assert!(
        text.contains("# aigit-setup start\n/.agents/plugins/aigit-agent/\n# aigit-setup end\n"),
        "{text}"
    );

    // 幂等重跑无改动。
    assert!(!apply(&g, Some(&tmp.0), &roots()).unwrap().0);

    // 没有宿主生成物要忽略：撤掉自己的块，用户的行原样留着。
    assert!(apply(&g, Some(&tmp.0), &[]).unwrap().0);
    assert_eq!(
        fs::read_to_string(&ex).unwrap(),
        "# user header\n*.log\n.claude/\n"
    );
    assert!(!apply(&g, Some(&tmp.0), &[]).unwrap().0);
}

#[test]
fn skips_tracked_directory_and_writes_nothing_if_all_covered() {
    let tmp = TmpRepo::new("tracked");
    fs::create_dir_all(tmp.0.join(".agents/plugins/aigit-agent")).unwrap();
    fs::write(
        tmp.0.join(".agents/plugins/aigit-agent/readme.txt"),
        "tracked\n",
    )
    .unwrap();
    assert!(
        Command::new("git")
            .current_dir(&tmp.0)
            .args(["add", ".agents/plugins/aigit-agent/readme.txt"])
            .status()
            .unwrap()
            .success()
    );
    let g = Git::discover(&tmp.0, false).unwrap();
    let ex = exclude_path(&g);
    fs::write(&ex, "/.claude\n").unwrap();

    // `.claude` 已在 exclude、agy 插件目录已被跟踪 -> 不写空标记块。
    assert!(!apply(&g, Some(&tmp.0), &roots()).unwrap().0);
    assert_eq!(fs::read_to_string(&ex).unwrap(), "/.claude\n");
}

#[test]
fn apply_with_roots_preserves_other_blocks_and_recomputes_own_block() {
    let tmp = TmpRepo::new("recompute");
    let g = Git::discover(&tmp.0, false).unwrap();
    let ex = exclude_path(&g);
    fs::write(
        &ex,
        "# user\n*.log\n\n# other-host start\n/.other/cfg.json\n# other-host end\n",
    )
    .unwrap();

    let (changed1, _) = apply_with_roots(&g, Some(&tmp.0), |mut cur| {
        cur.push(".agents/plugins/aigit-agent/".into());
        cur
    })
    .unwrap();
    assert!(changed1);

    let (changed2, _) = apply_with_roots(&g, Some(&tmp.0), |mut cur| {
        cur.push(".claude/settings.json".into());
        cur
    })
    .unwrap();
    assert!(changed2);

    let text = fs::read_to_string(&ex).unwrap();
    assert!(text.contains("# user\n*.log\n"), "{text}");
    assert!(
        text.contains("# other-host start\n/.other/cfg.json\n# other-host end\n"),
        "{text}"
    );
    assert!(
            text.contains(
                "# aigit-setup start\n/.agents/plugins/aigit-agent/\n/.claude/settings.json\n# aigit-setup end\n"
            ),
            "{text}"
        );
}

#[cfg(unix)]
#[test]
fn apply_rejects_symlinked_exclude_without_overwriting_target() {
    let tmp = TmpRepo::new("symlink-exclude");
    let g = Git::discover(&tmp.0, false).unwrap();
    let ex = exclude_path(&g);
    let outside = tmp.0.join("outside.txt");
    fs::write(&outside, "# keep\n").unwrap();
    let _ = fs::remove_file(&ex);
    std::os::unix::fs::symlink(&outside, &ex).unwrap();

    let err = apply(&g, Some(&tmp.0), &roots()).unwrap_err();
    assert!(err.message.contains("符号链接"), "{}", err.message);
    assert!(fs::symlink_metadata(&ex).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "# keep\n");
}
