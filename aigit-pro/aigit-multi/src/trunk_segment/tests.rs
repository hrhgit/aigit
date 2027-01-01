use super::*;

fn paths_overlap(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|r| r.starts_with('/'))
        || b.strip_prefix(a).is_some_and(|r| r.starts_with('/'))
}

// 用原来的逐笔差异和逐对路径比较作对照。构造树，不依赖工作目录能否检出这些文件名。
#[test]
fn rollback_target_matches_commit_by_commit_scan() {
    let dir = aigit_test_kit::TestRepo::scratch("yield-target", "trees");
    std::fs::create_dir(&dir.repo).unwrap();
    dir.git(&dir.repo, &["init", "-q"]);
    dir.git(&dir.repo, &["config", "user.name", "Tester"]);
    dir.git(
        &dir.repo,
        &["config", "user.email", "tester@example.invalid"],
    );
    let repo = Repo::discover(&dir.repo).unwrap();
    let blob = repo
        .run_input(&["hash-object", "-w", "--stdin"], Some(b"x"))
        .unwrap()
        .checked(|| "hash-object".into())
        .unwrap()
        .text();
    let commit = |paths: &[&str], parent: Option<&str>| {
        let entries: String = paths
            .iter()
            .map(|p| format!("100644 blob {blob}\t{p}\0"))
            .collect();
        let tree = repo
            .run_input(&["mktree", "-z"], Some(entries.as_bytes()))
            .unwrap()
            .checked(|| "mktree".into())
            .unwrap()
            .text();
        let mut args = vec!["commit-tree", &tree, "-m", "landing"];
        if let Some(parent) = parent {
            args.extend(["-p", parent]);
        }
        repo.ok(&args).unwrap()
    };
    let base = commit(&["old"], None);
    let mut prev = base.clone();
    let mut segment = LocalSegment::default();
    for paths in [
        &["old", "a-other"][..],
        &["old", "a-other", "middle"],
        &["old", "a-other", "middle"], // 空差异不能丢掉该笔记录。
        &["new", "a-other", "middle", "\nodd\tname"], // 重命名按删旧、加新检查。
    ] {
        let sha = commit(paths, Some(&prev));
        segment.commits.push(SegmentCommit {
            sha: sha.clone(),
            first_parent: Some(prev),
            subject: String::new(),
            kind: SegmentCommitKind::OwnLanding {
                change: String::new(),
                version: String::new(),
                live: true,
            },
        });
        prev = sha;
    }
    for (path, cut) in [
        ("a-other", 0),
        ("middle", 1),
        ("old", 3),
        ("new", 3),
        ("new/child", 3),
        ("\nodd\tname", 3),
        ("a", 0),
    ] {
        let expected = segment
            .commits
            .iter()
            .find(|c| {
                let out = repo
                    .checked(&[
                        "diff-tree",
                        "--no-commit-id",
                        "--name-only",
                        "--no-renames",
                        "-r",
                        "-z",
                        c.first_parent.as_deref().unwrap(),
                        &c.sha,
                    ])
                    .unwrap();
                out.stdout
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .any(|s| paths_overlap(&String::from_utf8_lossy(s), path))
            })
            .and_then(|c| c.first_parent.clone())
            .unwrap_or_else(|| base.clone());
        assert_eq!(
            expected,
            segment.commits[cut].first_parent.as_deref().unwrap()
        );
        assert_eq!(
            choose_rollback_target(&repo, &segment, &prev, &base, &[path.into()]).unwrap(),
            Some(expected),
            "{path:?}"
        );
    }

    // 第二批里先命中、再遇到缺失对象。旧算法会在读到坏对象前返回。
    segment.commits[2].sha = "0".repeat(40);
    let target = choose_rollback_target(&repo, &segment, &prev, &base, &["middle".into()]);
    assert_eq!(target.unwrap(), segment.commits[1].first_parent);
    assert!(choose_rollback_target(&repo, &segment, &prev, &base, &["absent".into()]).is_err());
}

#[test]
fn path_overlap_handles_exact_and_dir_file_conflicts() {
    let paths = [
        "a",
        "a/b.txt",
        "a/b",
        "ab.txt",
        "a/b.txt/deep",
        "中/文",
        "中",
        "中间",
    ];
    for conflict in paths {
        let conflicts = [conflict.to_owned()];
        let index = ConflictPaths::new(&conflicts);
        for file in paths {
            assert_eq!(
                index.overlaps(file),
                paths_overlap(file, conflict),
                "{file:?} {conflict:?}"
            );
        }
    }
}
