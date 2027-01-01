//! Exercise the automatic propagation path against real Git worktrees.
use crate::{common, started};
use common::Lab;
use std::fs;

// 成功写完后，逐项核对过的普通索引可直接用于安装。
#[test]
fn clean_follow_starts_no_git_per_directory() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let lab = Lab::new("speed-follow");
    let repo = lab.repo();
    let dirs = [lab.connect("one"), lab.connect("two"), lab.connect("three")];
    let old = lab.main();
    lab.write(&repo, "f.txt", "new version\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    let target = lab.main();
    assert_ne!(target, old);
    for dir in &dirs {
        assert_eq!(lab.git(dir, &["rev-parse", "HEAD"]), old);
    }
    let gits = started(&lab, &repo, "trace-follow", &["queue", "run"]);
    let tree = lab.git(&repo, &["rev-parse", "refs/aigit/main^{tree}"]);
    for dir in &dirs {
        assert_eq!(lab.git(dir, &["rev-parse", "HEAD"]), target);
        assert_eq!(lab.read(dir, "f.txt"), "new version\n");
        assert_eq!(lab.git(dir, &["write-tree"]), tree);
    }
    assert!(gits.is_empty(), "{gits:?}");
    let idle = started(&lab, &repo, "trace-idle", &["queue", "run"]);
    assert!(idle.is_empty(), "{idle:?}");
}

#[test]
fn clean_follow_rechecks_the_old_file_after_the_snapshot() {
    let lab = Lab::new("speed-follow-late");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    let old = lab.main();
    let initial = lab.read(&peer, "f.txt");
    lab.write(&repo, "f.txt", "incoming\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    let ret = lab.run(
        &repo,
        &["queue", "run"],
        &[("AIGIT_TEST_EDIT", "f.txt=late edit\n")],
        None,
    );
    assert_eq!(ret.code, 0, "{} {}", ret.out, ret.err);
    assert_eq!(lab.read(&peer, "f.txt"), "late edit\n");
    assert_eq!(lab.git(&peer, &["show", ":f.txt"]), initial.trim_end());
    assert_eq!(lab.git(&peer, &["rev-parse", "HEAD"]), old);
}

#[test]
fn clean_follow_does_not_write_through_a_hard_link() {
    let lab = Lab::new("speed-follow-link");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    let old = lab.read(&peer, "f.txt");
    fs::hard_link(peer.join("f.txt"), lab.root.join("other")).unwrap();
    lab.write(&repo, "f.txt", "incoming\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(lab.git(&peer, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.read(&peer, "f.txt"), "incoming\n");
    assert_eq!(lab.read(&lab.root, "other"), old);
}

#[test]
fn clean_follow_leaves_checkout_conversion_to_git() {
    let lab = Lab::new("speed-follow-convert");
    let repo = lab.repo();
    lab.write(&repo, ".gitattributes", "f.txt text eol=crlf\n");
    lab.quiet(&repo, &["land", "-m", "set attributes"]);
    let peer = lab.connect("peer");
    lab.write(&repo, "f.txt", "incoming\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    let gits = started(&lab, &repo, "trace-convert", &["queue", "run"]);
    assert_eq!(lab.git(&peer, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(fs::read(peer.join("f.txt")).unwrap(), b"incoming\r\n");
    assert!(gits.iter().any(|g| g == "read-tree"), "{gits:?}");
    assert_eq!(lab.status(&peer), "");
}

#[test]
fn clean_follow_accepts_a_clean_crlf_file_with_an_old_timestamp() {
    let lab = Lab::new("speed-follow-old-crlf");
    let repo = lab.repo();
    lab.git(&repo, &["config", "core.autocrlf", "input"]);
    let peer = lab.connect("peer");
    lab.write(&peer, "g.txt", "g\r\n");
    // The cached stat matches. Only Git's conversion makes the bytes equal.
    let file = fs::File::options()
        .write(true)
        .open(peer.join("g.txt"))
        .unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_670_000_000))
        .unwrap();
    drop(file);
    lab.git(&peer, &["add", "g.txt"]);
    assert_eq!(lab.status(&peer), "");
    lab.quiet(&peer, &["publish"]);
    assert_eq!(fs::read(peer.join("g.txt")).unwrap(), b"g\r\n");
    lab.write(&repo, "f.txt", "first\n");
    lab.write(&repo, "g.txt", "converted\n");
    lab.quiet(&repo, &["land", "-m", "replace both"]);
    let gits = started(&lab, &repo, "trace-old-crlf", &["queue", "run"]);
    assert_eq!(
        lab.git(&peer, &["rev-parse", "HEAD"]),
        lab.main(),
        "{gits:?}"
    );
    assert_eq!(lab.read(&peer, "f.txt"), "first\n");
    assert_eq!(lab.read(&peer, "g.txt"), "converted\n");
    assert!(gits.iter().any(|name| name == "read-tree"), "{gits:?}");
    assert_eq!(lab.status(&peer), "");
}

#[test]
fn clean_follow_keeps_decomposed_index_path_when_git_precomposes_arguments() {
    let lab = Lab::new("speed-follow-decomposed");
    let repo = lab.repo();
    let path = "e\u{301}.txt";
    lab.git(&repo, &["config", "core.precomposeUnicode", "false"]);
    lab.write(&repo, path, "old\n");
    lab.quiet(&repo, &["land", "-m", "seed decomposed name"]);
    lab.quiet(&repo, &["queue", "run"]);
    let peer = lab.connect("peer");
    lab.write(&repo, path, "new\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    let target = lab.main();
    assert_ne!(lab.git(&peer, &["rev-parse", "HEAD"]), target);
    lab.git(&repo, &["config", "core.precomposeUnicode", "true"]);
    let gits = started(&lab, &repo, "trace-follow", &["queue", "run"]);
    assert_eq!(lab.git(&peer, &["rev-parse", "HEAD"]), target, "{gits:?}");
    assert_eq!(lab.read(&peer, path), "new\n");
    assert!(
        lab.git(&peer, &["ls-files", "-z"])
            .split('\0')
            .any(|p| p == path)
    );
    assert_eq!(
        lab.git(&peer, &["write-tree"]),
        lab.git(&repo, &["rev-parse", "refs/aigit/main^{tree}"])
    );
    if std::env::var_os("AIGIT_NO_LIB").is_none() {
        // With Mac composition, add can see a second spelling as a local
        // path. Never install that private view in the real index.
        let merged = gits.iter().any(|g| g == "merge-tree");
        assert_eq!(
            gits.iter().filter(|g| *g == "update-index").count(),
            usize::from(merged),
            "{gits:?}"
        );
    }
}

#[test]
fn clean_follow_reuses_the_complete_index_across_path_changes() {
    let lab = Lab::new("speed-follow-index");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    lab.write(&repo, "nested/file", "added\n");
    lab.write(&repo, "f.txt", "changed\n");
    fs::remove_file(repo.join("g.txt")).unwrap();
    lab.quiet(&repo, &["land", "-m", "replace, add and delete"]);
    let gits = started(&lab, &repo, "trace-follow", &["queue", "run"]);
    assert_eq!(lab.git(&peer, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.read(&peer, "nested/file"), "added\n");
    assert_eq!(lab.read(&peer, "f.txt"), "changed\n");
    assert!(!peer.join("g.txt").exists());
    assert_eq!(lab.git(&peer, &["diff-files", "--name-only"]), "");
    assert_eq!(
        lab.git(&peer, &["write-tree"]),
        lab.git(&repo, &["rev-parse", "refs/aigit/main^{tree}"])
    );
    if std::env::var_os("AIGIT_NO_LIB").is_none() {
        assert!(!gits.iter().any(|g| g == "update-index"), "{gits:?}");
    } else {
        assert_eq!(gits.iter().filter(|g| *g == "update-index").count(), 2);
    }
}

#[test]
fn clean_follow_leaves_index_hooks_to_git() {
    let lab = Lab::new("speed-follow-index-hook");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    lab.write(&repo, "f.txt", "changed\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    common::write_exec(
        &repo.join(".git/hooks/post-index-change"),
        "#!/bin/sh\nprintf '%s\\n' \"$GIT_INDEX_FILE\" >> ../hooks-called\n",
    );
    let gits = started(&lab, &repo, "trace-hook", &["queue", "run"]);
    assert_eq!(lab.git(&peer, &["rev-parse", "HEAD"]), lab.main());
    let calls = lab.read(&lab.root, "hooks-called");
    assert!(calls.contains("aigit-index.edit."), "{calls}");
    assert!(gits.iter().any(|g| g == "add"), "{gits:?}");
    assert!(gits.iter().any(|g| g == "update-index"), "{gits:?}");
}

#[test]
fn clean_follow_requires_a_complete_sample_before_omitting_add() {
    let lab = Lab::new("speed-follow-cover");
    let repo = lab.repo();
    let added = lab.connect("added");
    let removed = lab.connect("removed");
    let edited = lab.connect("edited");
    let unrelated = lab.connect("unrelated");
    let old = lab.main();
    lab.write(&added, "dir/.local", "only here\n");
    fs::remove_file(removed.join("f.txt")).unwrap();
    lab.set_line(&edited, "f.txt", 1, "local");
    lab.write(&unrelated, "new", "not staged\n");
    lab.write(&repo, "dir/.local", "incoming\n");
    lab.write(&repo, "f.txt", "incoming\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    let gits = started(&lab, &repo, "trace-cover", &["queue", "run"]);
    for dir in [&added, &removed, &edited] {
        assert_eq!(lab.git(dir, &["rev-parse", "HEAD"]), old);
    }
    assert_eq!(lab.read(&added, "dir/.local"), "only here\n");
    assert!(!removed.join("f.txt").exists());
    assert_eq!(lab.line(&edited, "f.txt", 1), "local");
    assert_eq!(lab.git(&unrelated, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.status(&unrelated), "?? new");
    assert_eq!(lab.read(&unrelated, "new"), "not staged\n");
    assert!(gits.iter().filter(|g| *g == "add").count() >= 4, "{gits:?}");
}

#[test]
fn clean_follow_keeps_both_git_histories() {
    let lab = Lab::new("speed-follow-logs");
    let repo = lab.repo();
    let peer = lab.connect("hist");
    let old = lab.main();
    let branch = lab.branch(&peer);
    let dir = lab.git(&peer, &["rev-parse", "--absolute-git-dir"]);
    let head_log = std::path::Path::new(&dir).join("logs/HEAD");
    let shared_log = repo.join(".git/logs").join(&branch);
    let read = || {
        [
            fs::read_to_string(&head_log).unwrap(),
            fs::read_to_string(&shared_log).unwrap(),
        ]
    };
    let before = read();
    lab.write(&repo, "f.txt", "second\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    let target = lab.main();
    let gits = started(&lab, &repo, "trace-logs", &["queue", "run"]);
    assert_eq!(lab.git(&peer, &["rev-parse", "HEAD"]), target, "{gits:?}");
    let after = read();
    let line = after[0].strip_prefix(&before[0]).unwrap();
    assert_eq!(line, after[1].strip_prefix(&before[1]).unwrap());
    assert_eq!(line.lines().count(), 1);
    let who = lab.git(&peer, &["var", "GIT_COMMITTER_IDENT"]);
    let mut pieces = who.rsplitn(3, ' ');
    let zone = pieces.next().unwrap();
    let now: u64 = pieces.next().unwrap().parse().unwrap();
    let ident = pieces.next().unwrap();
    let time = line
        .strip_prefix(&format!("{old} {target} {ident} "))
        .unwrap()
        .strip_suffix(&format!(" {zone}\taigit: follow main\n"))
        .unwrap();
    assert!(time.parse::<u64>().unwrap() <= now);
    for name in ["HEAD", &branch] {
        assert_eq!(
            lab.git(&peer, &["rev-parse", &format!("{name}@{{1}}")]),
            old
        );
        assert_eq!(
            lab.git(&peer, &["reflog", "-1", "--format=%gs", name]),
            "aigit: follow main"
        );
    }
    if std::env::var_os("AIGIT_NO_LIB").is_none() {
        assert!(!gits.iter().any(|g| g == "update-ref"), "{gits:?}");
    }
}

#[test]
fn clean_follow_preserves_git_ref_hooks_and_packed_refs() {
    for mode in [
        "packed",
        "hook",
        "special-time",
        "shared",
        "committer",
        "zone",
    ] {
        let mut lab = Lab::new(&format!("speed-follow-{mode}"));
        let repo = lab.repo();
        let peer = lab.connect("peer");
        let branch = lab.branch(&peer);
        let old = lab.main();
        lab.write(&repo, "f.txt", "new\n");
        lab.quiet(&repo, &["land", "-m", "advance"]);
        match mode {
            "packed" => {
                lab.git(&repo, &["pack-refs", "--all", "--prune"]);
                assert!(!repo.join(".git").join(&branch).exists());
            }
            "hook" => common::write_exec(
                &repo.join(".git/hooks/reference-transaction"),
                "#!/bin/sh\nif [ \"$1\" = committed ]; then cat >> ../hook-changes; fi\n",
            ),
            "special-time" => lab
                .env
                .push(("GIT_COMMITTER_DATE".into(), "1730000000 +0530".into())),
            "shared" => {
                lab.git(&repo, &["config", "core.sharedRepository", "group"]);
            }
            "committer" => lab.env.push((
                "GIT_COMMITTER_EMAIL".into(),
                "override@example.invalid".into(),
            )),
            "zone" => lab.env.push(("TZ".into(), "UTC".into())),
            _ => unreachable!(),
        }
        let gits = started(&lab, &repo, "trace-refs", &["queue", "run"]);
        let main = lab.main();
        assert_eq!(lab.git(&peer, &["rev-parse", "HEAD"]), main);
        assert!(gits.iter().any(|g| g == "update-ref"), "{mode}: {gits:?}");
        if mode == "hook" {
            let changes = lab.read(&lab.root, "hook-changes");
            assert!(
                changes.contains(&format!("{old} {main} {branch}")),
                "{changes}"
            );
        }
        if mode == "special-time" {
            let line = lab.git(&peer, &["reflog", "--date=raw", "-1", "--format=%gd"]);
            assert_eq!(line, "HEAD@{1730000000 +0530}");
        }
        if mode == "committer" {
            assert_eq!(
                lab.git(&peer, &["reflog", "-1", "--format=%ge"]),
                "override@example.invalid"
            );
        }
        if mode == "zone" {
            let line = lab.git(&peer, &["reflog", "--date=raw", "-1", "--format=%gd"]);
            assert!(line.ends_with(" +0000}"), "{line}");
        }
    }
}

#[test]
fn clean_follow_asks_git_once_for_an_implicit_identity() {
    let mut lab = Lab::new("speed-follow-implicit");
    let repo = lab.repo();
    let dirs = [
        lab.connect("first"),
        lab.connect("second"),
        lab.connect("third"),
    ];
    lab.write(&repo, "f.txt", "incoming\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    lab.git(&repo, &["config", "--global", "--unset", "user.email"]);
    lab.env
        .push(("EMAIL".into(), "implicit@example.invalid".into()));
    let gits = started(&lab, &repo, "trace-implicit", &["queue", "run"]);
    let target = lab.main();
    for peer in dirs {
        assert_eq!(lab.git(&peer, &["rev-parse", "HEAD"]), target, "{gits:?}");
        let branch = lab.branch(&peer);
        for name in ["HEAD", &branch] {
            let line = lab.git(&peer, &["reflog", "-1", "--format=%gn <%ge> %gs", name]);
            assert_eq!(
                line, "tester <implicit@example.invalid> aigit: follow main",
                "{gits:?}"
            );
        }
    }
    if std::env::var_os("AIGIT_NO_LIB").is_none() {
        assert_eq!(gits, ["var"]);
    }
}

#[test]
fn clean_follow_keeps_branch_specific_identities_separate() {
    let lab = Lab::new("speed-follow-identities");
    let repo = lab.repo();
    let peers = [lab.connect("first"), lab.connect("second")];
    lab.write(&repo, "f.txt", "incoming\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    lab.git(&repo, &["config", "--global", "--unset", "user.email"]);
    for (n, peer) in peers.iter().enumerate() {
        let branch = lab.branch(peer);
        let branch = branch.strip_prefix("refs/heads/").unwrap();
        let file = lab.root.join(format!("identity-{n}"));
        fs::write(&file, format!("[user]\n email=user{n}@example.invalid\n")).unwrap();
        lab.git(
            &repo,
            &[
                "config",
                &format!("includeIf.onbranch:{branch}.path"),
                file.to_str().unwrap(),
            ],
        );
    }
    let gits = started(&lab, &repo, "trace-per-branch", &["queue", "run"]);
    let target = lab.main();
    for (n, peer) in peers.iter().enumerate() {
        assert_eq!(lab.git(peer, &["rev-parse", "HEAD"]), target, "{gits:?}");
        for name in ["HEAD", &lab.branch(peer)] {
            assert_eq!(
                lab.git(peer, &["reflog", "-1", "--format=%ge", name]),
                format!("user{n}@example.invalid")
            );
        }
    }
    assert_eq!(
        gits.iter().filter(|name| *name == "update-ref").count(),
        2,
        "{gits:?}"
    );
}

#[test]
fn clean_follow_respects_an_explicit_index_version() {
    let mut lab = Lab::new("speed-follow-index-version");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    lab.write(&repo, "f.txt", "new\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    lab.env.push(("GIT_INDEX_VERSION".into(), "4".into()));
    let gits = started(&lab, &repo, "trace-index-version", &["queue", "run"]);
    for command in ["add", "read-tree", "update-index"] {
        assert!(gits.iter().any(|name| name == command), "{gits:?}");
    }
    assert_eq!(lab.git(&peer, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.read(&peer, "f.txt"), "new\n");
    assert_eq!(lab.status(&peer), "");
}

#[test]
fn clean_follow_skips_only_proven_ignored_extras() {
    let lab = Lab::new("speed-follow-ignored");
    let repo = lab.repo();
    lab.write(
        &repo,
        ".gitignore",
        "/target\n.DS_Store\n*.swp\nworklog/.index/\n",
    );
    lab.write(&repo, "formal/.gitignore", ".lake/\n");
    lab.write(
        &repo,
        ".git/info/exclude",
        "/.agents/plugins/aigit-agent/\n/.claude/settings.json\n",
    );
    lab.quiet(&repo, &["land", "-m", "set ignore rules"]);
    let peer = lab.connect("peer");
    let files = [
        "target/debug/keep",
        "formal/.DS_Store",
        "worklog/.index/keep",
        "formal/.lake/keep",
        ".agents/plugins/aigit-agent/keep",
        ".claude/settings.json",
    ];
    for path in files {
        lab.write(&peer, path, "local\n");
    }
    assert_eq!(lab.status(&peer), "");
    lab.write(&repo, "f.txt", "new\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    let gits = started(&lab, &repo, "trace-ignored", &["queue", "run"]);
    assert_eq!(lab.git(&peer, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.read(&peer, "f.txt"), "new\n");
    assert_eq!(
        lab.git(&peer, &["write-tree"]),
        lab.git(&repo, &["rev-parse", "refs/aigit/main^{tree}"])
    );
    for path in files {
        assert_eq!(lab.read(&peer, path), "local\n", "{path}");
    }
    assert_eq!(lab.status(&peer), "");
    if std::env::var_os("AIGIT_NO_LIB").is_none() {
        assert!(gits.is_empty(), "{gits:?}");
    } else {
        assert!(gits.iter().any(|g| g == "add"), "{gits:?}");
    }
}

#[test]
fn clean_follow_preserves_forced_files_and_negative_rules() {
    let lab = Lab::new("speed-follow-real-ignored");
    let repo = lab.repo();
    lab.write(&repo, ".gitignore", "/target/\nlocal.txt\n");
    lab.write(&repo, "sub/.gitignore", "!local.txt\n");
    lab.quiet(&repo, &["land", "-m", "set ignore rules"]);
    let forced = lab.connect("forced");
    let visible = lab.connect("visible");
    let old = lab.main();
    // An existing private index must not mask a later git add -f.
    lab.quiet(&forced, &["publish"]);
    lab.write(&forced, "target/file", "staged\n");
    lab.git(&forced, &["add", "-f", "target/file"]);
    lab.write(&forced, "target/file", "local unstaged\n");
    lab.write(&visible, "sub/local.txt", "mine\n");
    lab.write(&repo, "sub/local.txt", "incoming\n");
    lab.write(&repo, "f.txt", "new\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    let gits = started(&lab, &repo, "trace-extra", &["queue", "run"]);
    assert_eq!(
        lab.git(&forced, &["rev-parse", "HEAD"]),
        lab.main(),
        "{gits:?}"
    );
    assert_eq!(lab.git(&forced, &["show", ":target/file"]), "staged");
    assert_eq!(lab.read(&forced, "target/file"), "local unstaged\n");
    assert_eq!(lab.status(&forced), "AM target/file");
    assert_eq!(lab.git(&visible, &["rev-parse", "HEAD"]), old);
    assert_eq!(lab.read(&visible, "sub/local.txt"), "mine\n");
    assert!(gits.iter().filter(|g| *g == "add").count() >= 2, "{gits:?}");

    let head = lab.main();
    lab.write(&repo, "target/file", "incoming clash\n");
    lab.git(&repo, &["add", "-f", "target/file"]);
    lab.quiet(&repo, &["land", "-m", "track the same file"]);
    assert_ne!(lab.main(), head);
    assert_eq!(
        lab.git(&repo, &["show", "refs/aigit/main:target/file"]),
        "incoming clash"
    );
    lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(lab.git(&forced, &["rev-parse", "HEAD"]), head);
    assert_eq!(lab.git(&forced, &["show", ":target/file"]), "staged");
    assert_eq!(lab.read(&forced, "target/file"), "local unstaged\n");
}

#[test]
fn clean_follow_writes_a_batch_of_modifications_and_new_files() {
    let lab = Lab::new("speed-follow-batch");
    let repo = lab.repo();
    lab.write(&repo, "sub/nested", "old\n");
    lab.quiet(&repo, &["land", "-m", "seed folder"]);
    let peer = lab.connect("peer");
    for (n, files) in [
        &["sub/nested", "f.txt", "g.txt"][..],
        &["a-new", "sub/new file", "f.txt", "sub/nested", "z-new"],
        &["another", "sub/another"],
    ]
    .into_iter()
    .enumerate()
    {
        for name in files {
            lab.write(&repo, name, &format!("{name} {n}\n"));
        }
        lab.quiet(&repo, &["land", "-m", "advance"]);
        let gits = started(&lab, &repo, &format!("trace-batch-{n}"), &["queue", "run"]);
        assert_eq!(
            lab.git(&peer, &["rev-parse", "HEAD"]),
            lab.main(),
            "{gits:?}"
        );
        for name in files {
            assert_eq!(lab.read(&peer, name), format!("{name} {n}\n"));
        }
        assert_eq!(
            lab.git(&peer, &["write-tree"]),
            lab.git(&repo, &["rev-parse", "refs/aigit/main^{tree}"])
        );
        assert_eq!(lab.git(&peer, &["diff-files", "--name-only"]), "");
        assert_eq!(lab.status(&peer), "");
        if std::env::var_os("AIGIT_NO_LIB").is_none() {
            assert!(gits.is_empty(), "{n} {gits:?}");
        } else {
            assert!(gits.iter().any(|g| g == "read-tree"), "{n} {gits:?}");
        }
    }
}

#[test]
fn clean_follow_checks_all_conversions_before_installing_the_first_file() {
    let lab = Lab::new("speed-follow-attrs");
    let repo = lab.repo();
    let peer = lab.connect("peer");
    lab.write(&repo, "f.txt", "first\n");
    lab.write(&repo, "z.txt", "convert\n");
    lab.write(&repo, ".gitattributes", "z.txt text eol=crlf\n");
    lab.quiet(&repo, &["land", "-m", "advance"]);
    let gits = started(&lab, &repo, "trace-new-attr", &["queue", "run"]);
    assert_eq!(
        lab.git(&peer, &["rev-parse", "HEAD"]),
        lab.main(),
        "{gits:?}"
    );
    assert_eq!(lab.read(&peer, "f.txt"), "first\n");
    assert_eq!(fs::read(peer.join("z.txt")).unwrap(), b"convert\r\n");
    assert_eq!(lab.status(&peer), "");
    assert!(gits.iter().any(|g| g == "read-tree"), "{gits:?}");
}
