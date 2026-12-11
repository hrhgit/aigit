use super::*;

// 124. 合并看被合进去那一边提交的 .gitattributes，不看命令是在哪个目录里跑的：同样的三棵树，结果一样。
#[test]
fn a_merge_does_not_depend_on_where_the_command_runs() {
    // 1. Uncommitted/ignored .gitattributes in the command's workdir must NOT leak into merge-tree.
    let lab = Lab::new("attr-cwd");
    let repo = lab.repo();
    let exclude = repo.join(".git").join("info").join("exclude");
    std::fs::write(&exclude, ".gitattributes\n").unwrap();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "one");
    lab.ok(&w1, &["publish"]);
    lab.write(&w2, ".gitattributes", "f.txt merge=union\n");
    lab.set_line(&w2, "f.txt", 2, "two");
    lab.ok(&w2, &["publish"]);
    let c1 = lab.change(&w1);
    let r = lab.request(json!({"op": "changes", "ids": [c1], "with": ["conflicts"]}));
    let found = r.json["changes"][0]["conflicts"]
        .as_array()
        .map_or(0, Vec::len);
    assert_eq!(found, 1, "untracked local .gitattributes leaked: {}", r.out);

    // 2. Committed .gitattributes in the merged tree (main) DOES take effect
    // regardless of cwd, even when neither cwd nor the worktree has it on disk.
    let lab2 = Lab::new("attr-tree");
    lab2.no_follow();
    let (a, b) = (lab2.connect("w1"), lab2.connect("w2"));
    lab2.set_line(&a, "f.txt", 2, "one");
    lab2.quiet(&a, &["publish"]);
    lab2.write(&b, ".gitattributes", "f.txt merge=union\n");
    lab2.set_line(&b, "f.txt", 2, "two");
    assert_eq!(lab2.ok(&b, &["land"])["entry"]["state"], "landed");
    lab2.settle();
    assert!(!lab2.repo().join(".gitattributes").exists());
    assert!(!a.join(".gitattributes").exists());
    // Query from the main repo dir (which has no .gitattributes on disk).
    let ca = lab2.change(&a);
    let r = lab2.request(json!({"op": "changes", "ids": [ca], "with": ["conflicts"]}));
    let found = r.json["changes"][0]["conflicts"]
        .as_array()
        .map_or(99, Vec::len);
    assert_eq!(
        found, 0,
        ".gitattributes in main tree must apply via --attr-source: {}",
        r.out
    );
}

// 不同 git 版本号下合并路径兼容（2.43–2.45 涵盖 2.45 接树与临时提交切换边界）。
#[test]
fn merge_works_across_git_versions() {
    for git_ver in ["2.43.0", "2.44.0", "2.45.0"] {
        let mut lab = Lab::new(&format!("git-ver-{git_ver}"));
        lab.env
            .push(("AIGIT_TEST_GIT_VERSION".into(), git_ver.to_string()));
        let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
        lab.set_line(&w1, "f.txt", 2, "side-1");
        lab.set_line(&w2, "f.txt", 2, "side-2");
        lab.set_line(&w3, "f.txt", 9, "side-3");
        lab.quiet(&w1, &["sync"]);
        let seen = lab.quiet(&w2, &["sync"]);
        assert_eq!(
            seen["status"]["conflicts"].as_array().unwrap().len(),
            1,
            "git {git_ver}: {seen}"
        );
        lab.quiet(&w3, &["sync"]);
        assert_eq!(lab.ok(&w3, &["land"])["entry"]["state"], "landed");
        assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
        lab.settle();
        assert_eq!(lab.main_line("f.txt", 2), "side-1");
        assert_eq!(lab.main_line("f.txt", 9), "side-3");
        let blocked = lab.run(&w2, &["sync"], &[], None);
        assert_eq!(blocked.code, 1, "{} {}", blocked.out, blocked.err);
        assert_eq!(strings(&blocked.json["pending"]), ["f.txt"]);
    }
}
