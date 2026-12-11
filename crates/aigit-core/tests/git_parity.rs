//! Parity between the in-process git library and spawning git for reads,
//! non-UTF-8 paths, and writing commits and refs
//! (docs/core/acceptance/workdir-and-branch.md #25, docs/core/platforms.md).
mod common;

use common::{How, MAIN, Repo, library_is_off, logged, said};
use std::fs;

/// A history with what the questions can run into: files that come and go,
/// a file that becomes a directory, a link, a file made runnable, a
/// submodule pointer, two branches that each took the other in, a history
/// of its own, a tag. Returns every commit.
fn varied(repo: &Repo) -> Vec<String> {
    let put = |path: &str, text: &str| {
        let file = repo.dir().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    };
    let commit = |message: &str| {
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-q", "--allow-empty", "-m", message]);
        repo.git(&["rev-parse", "HEAD"])
    };
    put("f.txt", "one\n");
    put("d/x.txt", "x\n");
    put("d/sub/y.txt", "y\n");
    put("swap", "a file\n");
    put("run.sh", "#!/bin/sh\n");
    let a = commit("a");
    repo.git(&["checkout", "-q", "-b", "side"]);
    put("d/x.txt", "x on side\n");
    put("new/z.txt", "z\n");
    fs::remove_file(repo.dir().join("f.txt")).unwrap();
    let b = commit("b\n\nsecond paragraph\n\nKey: value");
    repo.git(&["checkout", "-q", "main"]);
    fs::remove_file(repo.dir().join("swap")).unwrap();
    put("swap/inner.txt", "now a directory\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let run = repo.dir().join("run.sh");
        fs::set_permissions(run, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("d/x.txt", repo.dir().join("link")).unwrap();
    }
    let c = commit("c");
    // Each side takes the other in: after that they have two best common ancestors.
    repo.git(&["merge", "-q", "--no-ff", "-m", "main takes side", &b]);
    repo.git(&["checkout", "-q", "side"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "side takes main", &c]);
    put("d/x.txt", "x again on side\n");
    commit("later on side");
    repo.git(&["checkout", "-q", "main"]);
    put("f2.txt", "more\n");
    commit("later on main");
    // A submodule pointer comes, goes (it has no directory), and a file takes its place.
    let pointer = format!("160000,{a},vendor/lib");
    repo.git(&["update-index", "--add", "--cacheinfo", &pointer]);
    repo.git(&["commit", "-q", "-m", "a submodule pointer"]);
    commit("the pointer is gone");
    put("vendor/lib", "a file where the pointer was\n");
    commit("a file in its place");
    repo.git(&["tag", "-a", "-m", "a tag", "v1", &c]);
    repo.git(&["checkout", "-q", "--orphan", "lone"]);
    commit("a history of its own");
    repo.git(&["checkout", "-q", "main"]);
    let all = repo.git(&["rev-list", "--all"]);
    all.lines().map(str::to_string).collect()
}

// 库在进程内答的，和启动 git 答的，逐条一样；该库答的，一个 git 也不启动。
#[test]
fn the_library_and_the_program_say_the_same() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("same");
    let commits = varied(&repo);
    let tag = repo.git(&["rev-parse", "v1"]);
    let tree = repo.git(&["rev-parse", "main^{tree}"]);
    let blob = repo.git(&["rev-parse", "main:f2.txt"]);
    repo.git(&["update-ref", "refs/aigit/x/1", &commits[0]]);
    repo.git(&["update-ref", "refs/aigit/tagged", &tag]);
    repo.git(&["symbolic-ref", "refs/heads/other-name", "refs/heads/side"]);
    let (lib, program) = (repo.open(How::Library), repo.open(How::Program));

    // What is there.
    let mut names = commits.clone();
    names.extend([tag.clone(), tag.to_uppercase()]);
    for name in ["heads/main", "heads/side", "heads/lone", "heads/other-name"] {
        names.push(format!("refs/{name}"));
    }
    names.extend([
        "refs/aigit/x/1".to_string(),
        "refs/aigit/tagged".to_string(),
    ]);
    for name in &names {
        assert_eq!(said(lib.rev(name)), said(program.rev(name)), "{name}");
        assert!(lib.rev(name).unwrap().is_some(), "{name}");
        assert_eq!(
            said(lib.tree_of(name)),
            said(program.tree_of(name)),
            "{name}"
        );
        let (ours, theirs) = (lib.commit_info(name), program.commit_info(name));
        assert_eq!(said(ours), said(theirs), "{name}");
    }
    assert_eq!(said(lib.tree_of(&tree)), said(program.tree_of(&tree)));
    for a in &commits {
        for b in &commits {
            let pair = format!("{a} {b}");
            let (ours, theirs) = (lib.merge_base(a, b), program.merge_base(a, b));
            assert_eq!(said(ours), said(theirs), "{pair}");
            let (ours, theirs) = (lib.is_ancestor(a, b), program.is_ancestor(a, b));
            assert_eq!(said(ours), said(theirs), "{pair}");
            let (ours, theirs) = (
                lib.is_first_parent_ancestor(a, b),
                program.is_first_parent_ancestor(a, b),
            );
            assert_eq!(said(ours), said(theirs), "fp {pair}");
            let (l_diff, p_diff) = (
                lib.main_diff(a, b).unwrap(),
                program.main_diff(a, b).unwrap(),
            );
            assert_eq!(
                l_diff.rewritten, p_diff.rewritten,
                "main_diff rewritten {pair}"
            );
            assert_eq!(
                l_diff.fork_steps_back, p_diff.fork_steps_back,
                "main_diff back {pair}"
            );
            assert_eq!(
                l_diff.batches.len(),
                p_diff.batches.len(),
                "main_diff batches {pair}"
            );
            let (ours, theirs) = (lib.changed(a, b), program.changed(a, b));
            assert_eq!(said(ours), said(theirs), "{pair}");
            let (ours, theirs) = (lib.added(a, b), program.added(a, b));
            assert_eq!(said(ours), said(theirs), "{pair}");
        }
    }
    let mut lines = 0;
    for to in &commits {
        let (ours, theirs) = (
            lib.log_first_parent(None, to),
            program.log_first_parent(None, to),
        );
        assert_eq!(logged(ours), logged(theirs), "{to}");
        let line = repo.git(&["rev-list", "--first-parent", to]);
        for from in line.lines() {
            let ours = lib.log_first_parent(Some(from), to);
            let theirs = program.log_first_parent(Some(from), to);
            assert_eq!(logged(ours), logged(theirs), "{from}..{to}");
            lines += 1;
        }
    }
    assert!(lines > 20, "{lines}");
    assert_eq!(lib.started(), 0, "all of this is answered inside");
    assert!(program.started() > 100);

    let absent = "0".repeat(40);
    // Missing/GC'd `from` commit triggers rewritten full replay identically in gix and git.
    let l_diff = lib.main_diff(&absent, &commits[0]).unwrap();
    let p_diff = program.main_diff(&absent, &commits[0]).unwrap();
    assert!(l_diff.rewritten && p_diff.rewritten);
    assert_eq!(l_diff.batches.len(), p_diff.batches.len());

    // What is not there, or is something else, or is listed by more than one line of history.
    for name in [&tree, &blob, &absent, &"refs/heads/none".to_string()] {
        assert_eq!(said(lib.rev(name)), said(program.rev(name)), "{name}");
        assert_eq!(lib.rev(name).unwrap(), None, "{name}");
        let (ours, theirs) = (lib.commit_info(name), program.commit_info(name));
        assert_eq!(said(ours), said(theirs), "{name}");
        let first = &commits[0];
        let (ours, theirs) = (lib.merge_base(name, first), program.merge_base(name, first));
        assert_eq!(said(ours), said(theirs), "{name}");
        let (ours, theirs) = (
            lib.is_ancestor(first, name),
            program.is_ancestor(first, name),
        );
        assert_eq!(said(ours), said(theirs), "{name}");
        let (ours, theirs) = (
            lib.is_first_parent_ancestor(first, name),
            program.is_first_parent_ancestor(first, name),
        );
        assert_eq!(said(ours), said(theirs), "fp {name}");
    }
    assert_eq!(said(lib.tree_of(&blob)), said(program.tree_of(&blob)));
    assert_eq!(
        said(lib.changed(&tree, &commits[0])),
        said(program.changed(&tree, &commits[0]))
    );
    assert_eq!(
        said(lib.changed(&blob, &commits[0])),
        said(program.changed(&blob, &commits[0]))
    );
    for from in &commits {
        for to in &commits {
            let ours = lib.log_first_parent(Some(from), to);
            let theirs = program.log_first_parent(Some(from), to);
            assert_eq!(logged(ours), logged(theirs), "{from}..{to}");
        }
    }
    assert!(lib.started() > 0, "the rest is confirmed by a git");
}

// 名字不是 UTF-8 的文件：两边都拒绝，说法一样。
#[cfg(unix)]
#[test]
fn a_name_that_is_not_text_is_refused_either_way() {
    if library_is_off() {
        return;
    }
    use std::os::unix::ffi::OsStrExt;
    let repo = Repo::new("bytes");
    let one = repo.commit("one");
    let odd = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
    fs::write(repo.dir().join(odd), "x\n").unwrap();
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "an odd name"]);
    let two = repo.git(&["rev-parse", "HEAD"]);
    let (lib, program) = (repo.open(How::Library), repo.open(How::Program));
    assert_eq!(said(lib.changed(&one, &two)), "error path");
    assert_eq!(said(program.changed(&one, &two)), "error path");
    assert_eq!(lib.started(), 0);
}

/// How many lines git keeps of the moves of a ref.
fn kept(repo: &Repo, name: &str) -> usize {
    let file = repo.dir().join(".git/logs").join(name);
    fs::read_to_string(file).unwrap_or_default().lines().count()
}

// 库写的提交和 git 写的是同一个编号。引用：两边结果一样；库只新建 aigit 自己的引用，移动和删除每次都是一个 git。
#[test]
fn what_the_library_writes_is_what_git_writes() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("writes");
    repo.git(&["config", "user.name", "tester"]);
    repo.git(&["config", "user.email", "tester@example.invalid"]);
    let one = repo.commit("one");
    let two = repo.commit("two");
    let three = repo.commit("three");
    let tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
    let (lib, program) = (repo.open(How::Library), repo.open(How::Program));

    let who = aigit_core::Ident {
        name: "某人 Some One".into(),
        email: "who@example.invalid".into(),
    };
    let messages = [
        "plain\n",
        "no line break at the end",
        "\n\nblank lines first\n",
        "标题\n\n正文\n\nAigit-Change: c1\n",
    ];
    for message in messages {
        for parents in [vec![], vec![one.as_str()], vec![one.as_str(), two.as_str()]] {
            let ours = lib.commit_tree(&tree, &parents, message, &who, 1_700_000_000);
            let theirs = program.commit_tree(&tree, &parents, message, &who, 1_700_000_000);
            assert_eq!(said(ours), said(theirs), "{message:?} {parents:?}");
        }
    }
    assert_eq!(lib.started(), 0, "written inside");
    // Names that git tidies, and what it refuses, are left to it.
    for name in [" spaces around ", "ends with a dot.", "a <b> c", ""] {
        let who = aigit_core::Ident {
            name: name.into(),
            email: "who@example.invalid".into(),
        };
        let ours = lib.commit_tree(&tree, &[&one], "m\n", &who, 1_700_000_000);
        let theirs = program.commit_tree(&tree, &[&one], "m\n", &who, 1_700_000_000);
        assert_eq!(said(ours), said(theirs), "{name:?}");
    }
    assert_eq!(
        said(lib.commit_tree(&one, &[], "m\n", &who, 1)),
        "error git",
        "not a tree"
    );

    for (git, branch, own) in [
        (&lib, "refs/heads/by-library", "refs/aigit/t/library"),
        (&program, "refs/heads/by-program", "refs/aigit/t/program"),
    ] {
        assert_eq!(
            git.update_ref(branch, &one, None, None).unwrap(),
            aigit_core::RefUpdate::Moved,
            "made"
        );
        assert_eq!(
            git.update_ref(branch, &two, Some(&one), None).unwrap(),
            aigit_core::RefUpdate::Moved,
            "from where it is"
        );
        assert_eq!(
            git.update_ref(branch, &three, Some(&one), None).unwrap(),
            aigit_core::RefUpdate::Raced {
                now: Some(two.clone())
            },
            "not from where it is not"
        );
        assert_eq!(repo.git(&["rev-parse", branch]), two);
        assert_eq!(
            git.update_ref(branch, &one, None, None).unwrap(),
            aigit_core::RefUpdate::Moved,
            "wherever it is"
        );
        assert_eq!(repo.git(&["rev-parse", branch]), one);

        assert_eq!(
            git.update_ref(own, &three, None, None).unwrap(),
            aigit_core::RefUpdate::Moved
        );
        assert_eq!(repo.git(&["rev-parse", own]), three);
        assert_eq!(
            git.update_ref(own, &two, Some(&three), None).unwrap(),
            aigit_core::RefUpdate::Moved
        );
        assert_eq!(
            git.update_ref(own, &one, Some(&three), None).unwrap(),
            aigit_core::RefUpdate::Raced {
                now: Some(two.clone())
            }
        );
        assert_eq!(git.ref_commit(own).unwrap(), Some(two.clone()));
        git.delete_ref(own);
        assert_eq!(git.ref_commit(own).unwrap(), None);
        // The same when it is in the packed list.
        assert_eq!(
            git.update_ref(own, &two, None, None).unwrap(),
            aigit_core::RefUpdate::Moved
        );
        repo.git(&["pack-refs", "--all", "--prune"]);
        assert_eq!(git.ref_commit(own).unwrap(), Some(two.clone()));
        assert_eq!(
            git.update_ref(own, &three, Some(&two), None).unwrap(),
            aigit_core::RefUpdate::Moved
        );
        assert_eq!(git.ref_commit(own).unwrap(), Some(three.clone()));
        git.delete_ref(own);
        assert_eq!(git.ref_commit(own).unwrap(), None);
        assert!(!repo.git(&["for-each-ref"]).contains(own));
        git.delete_ref(own); // not there: nothing happens
    }
    assert_eq!(kept(&repo, "refs/heads/by-library"), 3);
    assert_eq!(kept(&repo, "refs/heads/by-program"), 3);
    assert_eq!(kept(&repo, "refs/aigit/t/library"), 0, "none kept of ours");

    // Who does it. The library makes a ref of ours and reads where one is.
    // Moving a ref from a known place, and deleting one, is a git each
    // time: git reads where the ref is while it holds the lock on it.
    let own = "refs/aigit/t/who";
    let gits = |what: &dyn Fn()| {
        let before = lib.started();
        what();
        lib.started() - before
    };
    let made = || {
        assert_eq!(
            lib.update_ref(own, &one, None, None).unwrap(),
            aigit_core::RefUpdate::Moved
        )
    };
    assert_eq!(gits(&made), 0, "made inside");
    let read = || assert_eq!(lib.ref_commit(own).unwrap(), Some(one.clone()));
    assert_eq!(gits(&read), 0, "read inside");
    let moved = || {
        assert_eq!(
            lib.update_ref(own, &two, Some(&one), None).unwrap(),
            aigit_core::RefUpdate::Moved
        )
    };
    assert_eq!(gits(&moved), 1, "moved by a git");
    // Main moves and the spent ref goes in one step: both, or neither.
    let both = || {
        assert_eq!(
            lib.update_and_drop(MAIN, &two, &three, own).unwrap(),
            aigit_core::RefUpdate::Moved
        )
    };
    assert_eq!(gits(&both), 1);
    assert_eq!(repo.git(&["rev-parse", MAIN]), two);
    assert_eq!(lib.ref_commit(own).unwrap(), None);
    made();
    let neither = || {
        assert_eq!(
            lib.update_and_drop(MAIN, &one, &three, own).unwrap(),
            aigit_core::RefUpdate::Raced {
                now: Some(two.clone())
            }
        )
    };
    assert_eq!(gits(&neither), 1);
    assert_eq!(repo.git(&["rev-parse", MAIN]), two);
    read();
    assert_eq!(gits(&|| lib.delete_ref(own)), 1, "deleted by a git");
    let branch = || {
        assert_eq!(
            lib.update_ref("refs/heads/other", &one, None, None)
                .unwrap(),
            aigit_core::RefUpdate::Moved
        )
    };
    assert_eq!(gits(&branch), 1, "a branch is not ours to make");
}
