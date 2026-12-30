use super::*;

#[test]
fn shared_tag_requires_exact_second_line() {
    for (suffix, expected) in [
        ("\n# aigit-disk: shared", true),
        ("\r\n# aigit-disk: shared\r\n# other", true),
        ("\n# aigit-disk: shared \n", false),
        ("\n\n# aigit-disk: shared\n", false),
        (" # aigit-disk: shared\n", false),
        ("", false),
    ] {
        assert_eq!(shared_marker(suffix.as_bytes()), expected, "{suffix:?}");
    }
}

#[test]
fn filter_leaf_entries_drops_parent_collapse_dirs() {
    let raw = vec![
        "build/".into(),
        "build/sub/".into(),
        "build/sub/node_modules/".into(),
        "logs/".into(),
        "logs/a.log".into(),
        "target/".into(),
        "target-extra/".into(),
    ];
    assert_eq!(
        filter_leaf_entries(raw),
        vec![
            "build/sub/node_modules/",
            "logs/a.log",
            "target-extra/",
            "target/",
        ]
    );
}

#[test]
fn within_candidate_matches_exact_and_descendant_only() {
    let cands = vec!["build".to_string(), "target".to_string()];
    assert!(is_within_any_candidate("build", &cands));
    assert!(is_within_any_candidate("build/sub/node_modules", &cands));
    assert!(!is_within_any_candidate("build2", &cands));
    assert!(!is_within_any_candidate("other/build", &cands));
}

#[test]
fn dedup_nested_keeps_outer_cache_only() {
    let mk = |rel: &str| {
        (
            rel.to_string(),
            CacheCandidate {
                path: PathBuf::from(format!("/wt/{rel}")),
                why: CacheWhy::Tag,
                scope: CacheScope::Worktree(PathBuf::from("/wt")),
                is_symlink: false,
                has_worktree: false,
                locked: false,
                protection: None,
            },
        )
    };
    let res = dedup_nested(vec![
        mk("build/sub/node_modules"),
        mk("build"),
        mk("build2"),
    ]);
    let paths: Vec<PathBuf> = res.into_iter().map(|c| c.path).collect();
    assert_eq!(
        paths,
        vec![PathBuf::from("/wt/build"), PathBuf::from("/wt/build2")]
    );
}

#[test]
fn cache_contains_worktree_matches_root_descendant_and_missing_paths() {
    let base = std::env::temp_dir().join(format!("aigit-disk-wt-check-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let tmp_cache = base.join("tmp");
    let nested_wt = tmp_cache.join("try");
    let sibling_wt = base.join("tmp2").join("try");
    fs::create_dir_all(&nested_wt).unwrap();
    fs::create_dir_all(&sibling_wt).unwrap();

    let missing_wt = tmp_cache.join("gone-wt");
    let wts = vec![
        normalize_path(&base),
        normalize_path(&nested_wt),
        normalize_path(&sibling_wt),
        normalize_path(&missing_wt),
    ];

    assert!(cache_contains_worktree(&tmp_cache, &wts));
    assert!(cache_contains_worktree(&nested_wt, &wts));
    assert!(cache_contains_worktree(&missing_wt, &wts));
    assert!(!cache_contains_worktree(&base.join("other"), &wts));

    // 只含不存在的工作目录时也命中。
    let only_missing = vec![normalize_path(&missing_wt)];
    assert!(cache_contains_worktree(&tmp_cache, &only_missing));

    // 名字前缀相似的兄弟目录不误判。
    let only_sibling = vec![normalize_path(&sibling_wt)];
    assert!(!cache_contains_worktree(&tmp_cache, &only_sibling));

    let _ = fs::remove_dir_all(&base);
}
