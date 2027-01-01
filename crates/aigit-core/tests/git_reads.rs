//! Reading refs, objects, commits, missing names, resting the library, and
//! tree additions (docs/core/acceptance/README.md #25, docs/core/platforms.md).

use crate::common::{BOTH, How, MAIN, Repo, answering, library_is_off};
use std::fs;

// 分支被别的进程移动、打包、删除之后，问到的都是当时的位置。
#[test]
fn a_branch_moved_by_someone_else_is_seen_where_it_is_now() {
    for how in BOTH {
        if how == How::Library && library_is_off() {
            continue;
        }
        a_branch_moved_by_someone_else_is_seen_where_it_is_now_as(how);
    }
}

fn a_branch_moved_by_someone_else_is_seen_where_it_is_now_as(how: How) {
    let repo = Repo::new(&format!("moved-{how:?}"));
    let one = repo.commit("one");
    let git = repo.open(how);
    assert_eq!(git.rev(MAIN).unwrap(), Some(one.clone()));
    assert!(
        answering(&git, how),
        "the questions go where the test means them to"
    );

    let two = repo.commit("two");
    assert_eq!(git.rev(MAIN).unwrap(), Some(two.clone()));
    assert_eq!(git.commit_info(&two).unwrap().parents, [one.as_str()]);

    // Into the packed list, with the loose file gone.
    repo.git(&["pack-refs", "--all", "--prune"]);
    assert_eq!(git.rev(MAIN).unwrap(), Some(two.clone()));
    let three = repo.commit("three");
    assert_eq!(git.rev(MAIN).unwrap(), Some(three.clone()));
    repo.git(&["pack-refs", "--all", "--prune"]);
    let four = repo.commit("four");
    repo.git(&["pack-refs", "--all", "--prune"]);
    assert_eq!(git.rev(MAIN).unwrap(), Some(four.clone()));

    // Backwards, as a rewritten main goes.
    repo.git(&["update-ref", MAIN, &one]);
    assert_eq!(git.rev(MAIN).unwrap(), Some(one.clone()));

    // Made, and gone again.
    assert_eq!(git.rev("refs/heads/side").unwrap(), None);
    repo.git(&["update-ref", "refs/heads/side", &three]);
    assert_eq!(git.rev("refs/heads/side").unwrap(), Some(three.clone()));
    repo.git(&["update-ref", "refs/aigit/x/1", &four]);
    assert_eq!(git.rev("refs/aigit/x/1").unwrap(), Some(four.clone()));
    repo.git(&["update-ref", "-d", "refs/heads/side"]);
    assert_eq!(git.rev("refs/heads/side").unwrap(), None);

    // By its exact name, a ref is what is there and nothing else: not a tag
    // that git finds under that name, not what a symbolic ref points at.
    assert_eq!(git.ref_commit(MAIN).unwrap(), Some(one.clone()));
    assert_eq!(git.ref_commit("refs/aigit/x/1").unwrap(), Some(four));
    assert_eq!(git.ref_commit("refs/aigit/x").unwrap(), None, "a directory");
    assert_eq!(git.ref_commit("refs/heads/main~1").unwrap(), None);
    repo.git(&["tag", "refs/aigit/gone", &three]);
    assert_eq!(git.rev("refs/aigit/gone").unwrap(), Some(three), "guessed");
    assert_eq!(git.ref_commit("refs/aigit/gone").unwrap(), None);
    repo.git(&["symbolic-ref", "refs/aigit/alias", MAIN]);
    let refused = git.ref_commit("refs/aigit/alias").unwrap_err();
    assert_eq!(refused.code, "bad_ref", "{}", refused.message);
    repo.git(&["pack-refs", "--all", "--prune"]);
    assert_eq!(git.ref_commit(MAIN).unwrap(), Some(one.clone()), "packed");
    assert!(
        answering(&git, how),
        "nothing here was a reason to give it up"
    );
}

// 第一次问过之后才产生的对象（松散的、打进包里的）都找得到。
#[test]
fn objects_made_later_are_found() {
    for how in BOTH {
        if how == How::Library && library_is_off() {
            continue;
        }
        objects_made_later_are_found_as(how);
    }
}

fn objects_made_later_are_found_as(how: How) {
    let repo = Repo::new(&format!("later-{how:?}"));
    let one = repo.commit("one");
    let git = repo.open(how);
    assert_eq!(git.rev(&one).unwrap(), Some(one.clone()));
    assert!(answering(&git, how));

    let two = repo.commit("two");
    assert_eq!(git.rev(&two).unwrap(), Some(two.clone()));
    assert_eq!(
        git.tree_of(&two).unwrap(),
        repo.git(&["rev-parse", &format!("{two}^{{tree}}")])
    );

    // Everything into one new pack; the loose objects and the old packs go.
    let three = repo.commit("three");
    repo.git(&["repack", "-a", "-d", "-q"]);
    repo.git(&["prune-packed", "-q"]);
    assert_eq!(git.rev(&three).unwrap(), Some(three.clone()));
    assert_eq!(git.commit_info(&three).unwrap().parents, [two.as_str()]);
    assert_eq!(
        git.tree_of(&one).unwrap(),
        repo.git(&["rev-parse", &format!("{one}^{{tree}}")])
    );
    let four = repo.commit("four");
    repo.git(&["repack", "-a", "-d", "-q"]);
    repo.git(&["prune-packed", "-q"]);
    assert_eq!(git.commit_info(&four).unwrap().parents, [three]);
    assert!(answering(&git, how));
}

// 提交的内容原样读出：多段说明、非英文、末尾的键值行。
#[test]
fn a_commit_reads_the_same_either_way() {
    for how in BOTH {
        if how == How::Library && library_is_off() {
            continue;
        }
        a_commit_reads_the_same_either_way_as(how);
    }
}

fn a_commit_reads_the_same_either_way_as(how: How) {
    let repo = Repo::new(&format!("commit-{how:?}"));
    let one = repo.commit("one");
    fs::write(repo.dir().join("f.txt"), "two\n").unwrap();
    repo.git(&["add", "-A"]);
    repo.git(&[
        "commit",
        "-q",
        "-m",
        "标题 with  two spaces",
        "-m",
        "正文第一行\n第二行",
        "-m",
        "Aigit-Change: c1\nAigit-Version: v1",
    ]);
    let two = repo.git(&["rev-parse", "HEAD"]);

    let git = repo.open(how);
    let info = git.commit_info(&two).unwrap();
    assert!(answering(&git, how));
    let raw = repo.git(&["cat-file", "commit", &two]);
    let (_, message) = raw.split_once("\n\n").unwrap();
    assert_eq!(info.message.trim_end(), message);
    assert_eq!(info.subject(), "标题 with  two spaces");
    assert_eq!(info.trailers("Aigit-Change"), ["c1"]);
    assert_eq!(info.trailers("Aigit-Version"), ["v1"]);
    assert_eq!(info.parents, [one]);
    assert_eq!(info.tree, repo.git(&["rev-parse", "HEAD^{tree}"]));
    assert_eq!(info.author.name, "tester");
    assert_eq!(info.author.email, "tester@example.invalid");
    assert_eq!(
        info.time.to_string(),
        repo.git(&["log", "-1", "--format=%at", &two])
    );
    // Asked again, and by a second handle on the same repository.
    assert_eq!(git.commit_info(&two).unwrap().message, info.message);
    assert_eq!(
        repo.open(how).commit_info(&two).unwrap().message,
        info.message
    );
}

// 不是提交的东西、不存在的东西、带空白或换行的名字：答“没有”，之后照常回答。
#[test]
fn what_is_not_there_is_not_there() {
    for how in BOTH {
        if how == How::Library && library_is_off() {
            continue;
        }
        what_is_not_there_is_not_there_as(how);
    }
}

fn what_is_not_there_is_not_there_as(how: How) {
    let repo = Repo::new(&format!("absent-{how:?}"));
    let one = repo.commit("one");
    let git = repo.open(how);
    let tree = git.tree_of(&one).unwrap();
    assert_eq!(tree, repo.git(&["rev-parse", "HEAD^{tree}"]));
    assert!(answering(&git, how));

    assert_eq!(git.rev(&tree).unwrap(), None, "a tree is not a commit");
    assert_eq!(git.rev(&"0".repeat(40)).unwrap(), None);
    assert_eq!(git.rev("refs/heads/none").unwrap(), None);
    assert!(git.commit_info(&"1".repeat(40)).is_err());
    assert!(
        answering(&git, how),
        "a plain no is no reason to give it up"
    );

    // No names of anything: the answer is no, and nothing is harmed.
    for odd in [
        "refs/heads/a b",
        "refs/heads/x\ninfo refs/heads/main",
        "refs/heads/x\tinfo",
        "refs/heads/main ",
        "",
    ] {
        assert_eq!(git.rev(odd).unwrap_or(None), None, "{odd:?}");
    }
    // The answers still belong to their questions.
    assert_eq!(git.rev(MAIN).unwrap(), Some(one.clone()));
    assert_eq!(git.tree_of(&one).unwrap(), tree);
    assert!(answering(&git, how));

    // HEAD means something else in every work tree, so it is asked there.
    let two = repo.commit("two");
    repo.git(&["checkout", "-q", "--detach", &one]);
    assert_eq!(git.at(&repo.dir()).rev("HEAD").unwrap(), Some(one));
    assert_eq!(git.rev(MAIN).unwrap(), Some(two));
}

// 让它休息之后，下一个问题照样有答案。
#[test]
fn after_a_rest_it_starts_again() {
    for how in BOTH {
        if how == How::Library && library_is_off() {
            continue;
        }
        after_a_rest_it_starts_again_as(how);
    }
}

fn after_a_rest_it_starts_again_as(how: How) {
    let repo = Repo::new(&format!("rest-{how:?}"));
    let one = repo.commit("one");
    let git = repo.open(how);
    assert_eq!(git.rev(MAIN).unwrap(), Some(one.clone()));
    assert!(answering(&git, how));
    git.rest();
    let two = repo.commit("two");
    assert_eq!(git.rev(MAIN).unwrap(), Some(two.clone()));
    assert!(answering(&git, how));
    assert_eq!(git.merge_base(&one, &two).unwrap(), Some(one.clone()));
    assert!(git.is_ancestor(&one, &two).unwrap());
    assert!(!git.is_ancestor(&two, &one).unwrap());
}

/// What only the second tree has: a file that came, not one that changed or
/// went. Where a file became a directory it is what is in the directory;
/// where a directory became a file, the file.
#[test]
fn added_is_what_the_second_tree_has_and_the_first_has_not() {
    let repo = Repo::new("added");
    let put = |path: &str, text: &str| {
        let file = repo.dir().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    };
    put("f.txt", "one\n");
    put("gone.txt", "x\n");
    put("swap", "a file\n");
    put("dir/inner.txt", "in a directory\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "one"]);
    let one = repo.git(&["rev-parse", "HEAD"]);
    put("f.txt", "changed\n");
    put("new/z.txt", "z\n");
    fs::remove_file(repo.dir().join("gone.txt")).unwrap();
    fs::remove_file(repo.dir().join("swap")).unwrap();
    put("swap/inner.txt", "now a directory\n");
    fs::remove_dir_all(repo.dir().join("dir")).unwrap();
    put("dir", "now a file\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "two"]);
    let two = repo.git(&["rev-parse", "HEAD"]);
    for how in BOTH {
        if library_is_off() && how == How::Library {
            continue;
        }
        let git = repo.open(how);
        assert_eq!(
            git.added(&one, &two).unwrap(),
            ["dir", "new/z.txt", "swap/inner.txt"],
            "{how:?}"
        );
        assert_eq!(
            git.added(&two, &one).unwrap(),
            ["dir/inner.txt", "gone.txt", "swap"],
            "{how:?}"
        );
        assert_eq!(git.added(&one, &one).unwrap(), [""; 0], "{how:?}");
    }
}

// #9 & #12: tree_paths_present 在子目录、含非 UTF-8 后代的目录以及缺失子树对象时与 gix 行为一致。
#[test]
fn tree_paths_present_subdir_non_utf8_and_missing_subtree_parity() {
    let repo = Repo::new("tree-paths-edge");
    fs::create_dir_all(repo.dir().join("dir/sub")).unwrap();
    fs::write(repo.dir().join("dir/sub/a.txt"), "a\n").unwrap();
    fs::write(repo.dir().join("top.txt"), "t\n").unwrap();
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "seed"]);

    let (lib, program) = (repo.open(How::Library), repo.open(How::Program));
    let (commit, sub_tree) = commit_with_non_utf8_path(&repo, &program);

    // 1. Subdir `self.work` + dir path + non-UTF-8 descendant: both library and program agree.
    let subdir = repo.dir().join("dir");
    let ask_both = ["dir", "dir/sub", "dir/sub/a.txt", "top.txt", "missing.txt"];
    let prog_sub = program
        .at(&subdir)
        .tree_paths_present(&commit, &ask_both)
        .unwrap();
    assert_eq!(
        prog_sub.iter().map(String::as_str).collect::<Vec<_>>(),
        ["dir/sub/a.txt", "top.txt"]
    );
    let prog_dir_only = program
        .at(&subdir)
        .tree_paths_present(&commit, &["dir"])
        .unwrap();
    assert!(
        prog_dir_only.is_empty(),
        "dir entry must not match: {prog_dir_only:?}"
    );
    if !library_is_off() {
        let lib_sub = lib
            .at(&subdir)
            .tree_paths_present(&commit, &ask_both)
            .unwrap();
        assert_eq!(lib_sub, prog_sub);
        assert!(
            lib.at(&subdir)
                .tree_paths_present(&commit, &["dir"])
                .unwrap()
                .is_empty()
        );
    }

    // 2. Missing subtree object: gix must return None and fall back to git (error), not silently
    // report the file as absent.
    let sub_obj = repo
        .dir()
        .join(".git/objects")
        .join(&sub_tree[..2])
        .join(&sub_tree[2..]);
    fs::remove_file(&sub_obj).unwrap();
    assert!(
        program
            .tree_paths_present(&commit, &["dir/sub/a.txt"])
            .is_err(),
        "git ls-tree must fail on missing subtree object"
    );
    if !library_is_off() {
        lib.rest();
        let before = lib.started();
        assert!(
            lib.tree_paths_present(&commit, &["dir/sub/a.txt"]).is_err(),
            "Inside::tree_contains must fall back to git on object error"
        );
        assert!(lib.started() > before, "fallback must invoke git");
    }
}

#[test]
fn shared_tree_changes_keep_both_modes_gitlinks_and_raw_paths() {
    use aigit_core::git::{ExistingEntry::File, TreeComparisons, TreeMode::*};
    use std::sync::Arc;

    let repo = Repo::new("tree-changes");
    let (commit, _) = commit_with_non_utf8_path(&repo, &repo.open(How::Program));
    let blob = repo.git(&["rev-parse", &format!("{commit}:top.txt")]);
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{commit},dir"),
    ]);
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("100755,{blob},top.txt"),
    ]);
    let tree = repo.git(&["write-tree"]);
    let batch = TreeComparisons::default();
    let compare = |how| {
        let mut git = repo.open(how);
        git.share_tree_comparisons(&batch);
        git.tree_changes(&tree, &commit)
    };
    if library_is_off() {
        assert!(compare(How::Library).is_none());
        return;
    }
    let changes = compare(How::Library).unwrap();
    assert!(Arc::ptr_eq(&changes, &compare(How::Library).unwrap()));
    assert!(compare(How::Program).is_none());
    assert_eq!(changes.len(), 4);
    assert_eq!(changes[0].path, b"dir");
    assert_eq!(
        changes[0].before,
        Some(File {
            mode: Commit,
            oid: commit.clone()
        })
    );
    assert_eq!(changes[0].after, None);
    assert_eq!(changes[1].path, b"dir/sub/a.txt");
    assert_eq!(changes[2].path, b"dir/sub/bad\xff.txt");
    assert_eq!(changes[2].before, None);
    assert_eq!(
        changes[2].after,
        Some(File {
            mode: Blob,
            oid: blob.clone()
        })
    );
    assert_eq!(changes[3].path, b"top.txt");
    assert_eq!(
        changes[3].before,
        Some(File {
            mode: BlobExecutable,
            oid: blob.clone()
        })
    );
    assert_eq!(
        changes[3].after,
        Some(File {
            mode: Blob,
            oid: blob
        })
    );
    repo.git(&["config", "diff.orderFile", "order"]);
    assert!(compare(How::Library).is_none());
}

fn commit_with_non_utf8_path(repo: &Repo, program: &aigit_core::Git) -> (String, String) {
    // Build a synthetic tree containing a non-UTF-8 sibling `dir/sub/bad\xff.txt`
    // using raw `git mktree -z` (portable, touches no OS filename encoding).
    let blob = program
        .exec_input(&["hash-object", "-w", "--stdin"], &[], Some(b"x\n"))
        .unwrap();
    assert_eq!(blob.code, 0);
    let blob = blob.stdout.trim();
    let sub_in = [
        format!("100644 blob {blob}\ta.txt\0").into_bytes(),
        [
            format!("100644 blob {blob}\tbad").into_bytes(),
            vec![0xff],
            b".txt\0".to_vec(),
        ]
        .concat(),
    ]
    .concat();
    let sub_tree = program
        .exec_input(&["mktree", "-z"], &[], Some(&sub_in))
        .unwrap()
        .stdout
        .trim()
        .to_string();
    let dir_tree = program
        .exec_input(
            &["mktree", "-z"],
            &[],
            Some(format!("040000 tree {sub_tree}\tsub\0").as_bytes()),
        )
        .unwrap()
        .stdout
        .trim()
        .to_string();
    let root_tree = program
        .exec_input(
            &["mktree", "-z"],
            &[],
            Some(format!("040000 tree {dir_tree}\tdir\0100644 blob {blob}\ttop.txt\0").as_bytes()),
        )
        .unwrap()
        .stdout
        .trim()
        .to_string();
    let commit = repo.git(&["commit-tree", &root_tree, "-m", "non-utf8"]);

    (commit, sub_tree)
}

// #39: merge_rules 按工作目录缓存，直到 rest() 才重读，避免反复启动 git config。
#[test]
fn merge_rules_is_cached_per_work_dir_until_rest() {
    let repo = Repo::new("merge-rules-cache");
    repo.commit("one");
    let program = repo.open(How::Program);
    let before = program.started();
    let r1 = program.merge_rules(true).unwrap();
    let after_first = program.started();
    assert_eq!(after_first, before + 1, "first CLI lookup starts one git");
    let r2 = program.merge_rules(true).unwrap();
    assert_eq!(r1, r2);
    assert_eq!(program.started(), after_first, "second lookup hits cache");

    // Mutating git config is picked up after rest().
    repo.git(&["config", "merge.default", "union"]);
    program.rest();
    let r3 = program.merge_rules(true).unwrap();
    assert_ne!(r3, r1);
    assert_eq!(program.started(), after_first + 1);

    // Worktree-scoped config (extensions.worktreeConfig) caches separately per `self.work`.
    repo.git(&["config", "extensions.worktreeConfig", "true"]);
    let wt = repo.dir().parent().unwrap().join("wt-cfg");
    repo.git(&["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()]);
    let wt_git = program.at(&wt);
    let wt_cfg = wt_git.run(&["config", "--worktree", "merge.default", "ours"]);
    assert!(wt_cfg.is_ok(), "{wt_cfg:?}");
    let lib = repo.open(How::Library);
    let b0 = lib.started();
    let main_rules = lib.at(&repo.dir()).merge_rules(true).unwrap();
    let wt_rules = lib.at(&wt).merge_rules(true).unwrap();
    assert_ne!(main_rules, wt_rules);
    let b1 = lib.started();
    assert_eq!(lib.at(&repo.dir()).merge_rules(true).unwrap(), main_rules);
    assert_eq!(lib.at(&wt).merge_rules(true).unwrap(), wt_rules);
    assert_eq!(lib.started(), b1, "worktree rules hit per-work cache");
    assert!(b1 > b0, "worktreeConfig bypassed gix once per worktree");
}

// first_parent_notes：gix 和 git log 在 0/1/2 级 fanout、空白 note、多条 note 与 limit 边界上
// 产出完全一致的结果，且内置库路径零 git 子进程。
#[test]
fn first_parent_notes_matches_between_library_and_program() {
    let repo = Repo::new("notes-parity");
    let c0 = repo.commit("c0");
    let c1 = repo.commit("c1");
    let c2 = repo.commit("c2");
    let c3 = repo.commit("c3");
    let notes_ref = "refs/notes/aigit";

    // Build a notes commit with mixed fanout: c0 at fanout 2, c2 at fanout 1, c3 at fanout 0,
    // and c1 with a whitespace-only note (must be skipped).
    let hash_blob = |text: &str| {
        let mut child = std::process::Command::new("git")
            .current_dir(repo.dir())
            .args(["hash-object", "-w", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let mktree = |input: &str| {
        let mut child = std::process::Command::new("git")
            .current_dir(repo.dir())
            .args(["mktree"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };

    let b0 = hash_blob("lint: ok\n\ntests: pass\n");
    let b1 = hash_blob("   \n\t\n");
    let b2 = hash_blob("left\u{1e}right\n");
    let b3 = hash_blob("tests: fail\n");

    // Fanout 2 for c0: aa/bb/cc...
    let t_c0_inner = mktree(&format!("100644 blob {b0}\t{}\n", &c0[4..]));
    let t_c0_outer = mktree(&format!("040000 tree {t_c0_inner}\t{}\n", &c0[2..4]));
    // Fanout 1 for c2: xx/yy... (handle possible prefix collision with c0 by using plain fanout 0 if same)
    let mut root_entries = vec![
        format!("100644 blob {b1}\t{c1}\n"),
        format!("100644 blob {b3}\t{c3}\n"),
    ];
    if c2[..2] != c0[..2] {
        let t_c2 = mktree(&format!("100644 blob {b2}\t{}\n", &c2[2..]));
        root_entries.push(format!("040000 tree {t_c0_outer}\t{}\n", &c0[..2]));
        root_entries.push(format!("040000 tree {t_c2}\t{}\n", &c2[..2]));
    } else {
        root_entries.push(format!("040000 tree {t_c0_outer}\t{}\n", &c0[..2]));
        root_entries.push(format!("100644 blob {b2}\t{c2}\n"));
    }
    root_entries.sort();
    let root_tree = mktree(&root_entries.concat());
    let notes_commit = repo.git(&["commit-tree", &root_tree, "-m", "notes"]);
    repo.git(&["update-ref", notes_ref, &notes_commit]);

    let (lib, program) = (repo.open(How::Library), repo.open(How::Program));
    for limit in [0, 1, 2, 3, 4, 50] {
        let prog_res = program.first_parent_notes(&c3, notes_ref, limit).unwrap();
        if !library_is_off() {
            let before = lib.started();
            let lib_res = lib.first_parent_notes(&c3, notes_ref, limit).unwrap();
            assert_eq!(lib_res, prog_res, "limit={limit}");
            assert_eq!(lib.started(), before, "limit={limit} must start 0 git");
        }
    }
    let all = program.first_parent_notes(&c3, notes_ref, 50).unwrap();
    assert_eq!(all.len(), 3, "{all:?}");
    assert_eq!(all[0], (c3.clone(), 0, "tests: fail".to_string()));
    assert_eq!(all[1], (c2.clone(), 1, "left\u{1e}right".to_string()));
    assert_eq!(
        all[2],
        (c0.clone(), 3, "lint: ok\n\ntests: pass".to_string())
    );
}
