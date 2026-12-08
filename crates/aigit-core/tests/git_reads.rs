//! Reading refs, objects, commits, missing names, resting the library, and
//! tree additions (docs/core/acceptance.md #25, docs/core/platforms.md).
mod common;

use common::{BOTH, How, MAIN, Repo, answering, library_is_off};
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
