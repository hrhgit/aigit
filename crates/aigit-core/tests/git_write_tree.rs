//! Writing the tree of an index inside the process and with `git write-tree`
//! (docs/core/acceptance/README.md #25, docs/core/performance/write-tree.md).

use crate::common::{How, Repo, library_is_off, said};
use std::fs;
use std::path::{Path, PathBuf};

/// An index file of its own, copied from the repository's.
fn copy_index(repo: &Repo, name: &str) -> PathBuf {
    let to = repo.root.join(name);
    fs::copy(repo.dir().join(".git/index"), &to).unwrap();
    to
}

/// The tree of the repository's index, from the library and from git, each
/// with a copy of its own (git writes what it worked out back into it).
/// They must say the same. Returns what they said and how many gits the
/// library's side started.
fn both(repo: &Repo) -> (String, usize) {
    let (ours, theirs) = (copy_index(repo, "lib-index"), copy_index(repo, "git-index"));
    let lib = repo.open(How::Library);
    let program = repo.open(How::Program);
    let said_lib = said(lib.write_tree(ours.to_str().unwrap()));
    let said_git = said(program.write_tree(theirs.to_str().unwrap()));
    assert_eq!(said_lib, said_git);
    assert!(program.started() > 0);
    if let Some(tree) = said_lib.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
        // Every tree it names is stored, whole.
        repo.git(&["ls-tree", "-r", "-t", tree]);
    }
    (said_lib, lib.started())
}

fn put(repo: &Repo, path: &str, text: &str) {
    let file = repo.dir().join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

/// An entry put into the index by hand, `mode,id,path`.
fn cacheinfo(repo: &Repo, mode: &str, id: &str, path: &str) {
    let info = format!("{mode},{id},{path}");
    repo.git(&["update-index", "--add", "--cacheinfo", &info]);
}

/// Names whose order in a tree differs from a plain sort (a directory sorts
/// as if its name ended in `/`), nested directories, a runnable file, a
/// link, a submodule pointer, names that are not ASCII.
fn varied(repo: &Repo) {
    let paths = [
        "a/inner",
        "a.txt",
        "a-b",
        "a0",
        "b/a/x",
        "b/a.txt",
        "b/a-",
        "b/a/y/z",
        "目录/文件 名.txt",
    ];
    for path in paths {
        put(repo, path, &format!("{path}\n"));
    }
    put(repo, "deep/one/two/three/four.txt", "deep\n");
    repo.git(&["add", "-A"]);
    let blob = repo.git(&["rev-parse", "HEAD:f.txt"]);
    cacheinfo(repo, "100755", &blob, "run.sh");
    cacheinfo(repo, "120000", &blob, "b/link");
    let head = repo.git(&["rev-parse", "HEAD"]);
    cacheinfo(repo, "160000", &head, "vendor/lib");
}

// 从索引写树：库写的和 git write-tree 写的是同一棵树，不起 git；索引里记着的
// 树（全对、改过一个文件之后一部分作废、一点没有）都一样；第 4 版索引、不存
// 校验和的索引也一样。
#[test]
fn the_library_writes_the_tree_git_writes() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("write-tree");
    repo.commit("one");
    varied(&repo);
    // No tree remembered yet: everything is worked out and stored.
    let (first, gits) = both(&repo);
    assert_eq!(gits, 0, "written inside");
    // All remembered and good.
    repo.git(&["write-tree"]);
    assert_eq!(both(&repo), (first.clone(), 0));
    // One file changed: the trees on its way up are worked out again, and
    // they are new.
    put(&repo, "b/a/y/z", "changed\n");
    repo.git(&["add", "-A"]);
    let (changed, gits) = both(&repo);
    assert_eq!(gits, 0);
    assert_ne!(changed, first);
    // A file goes, another comes in a new directory.
    fs::remove_file(repo.dir().join("a.txt")).unwrap();
    put(&repo, "new/dir/n.txt", "n\n");
    repo.git(&["add", "-A"]);
    assert_eq!(both(&repo).1, 0);
    // A file becomes a directory.
    fs::remove_file(repo.dir().join("a0")).unwrap();
    put(&repo, "a0/now.txt", "a directory now\n");
    repo.git(&["add", "-A"]);
    assert_eq!(both(&repo).1, 0);
    // Other ways of keeping the index.
    repo.git(&["update-index", "--index-version", "4"]);
    put(&repo, "deep/one/two/three/four.txt", "in version 4\n");
    repo.git(&["add", "-A"]);
    assert_eq!(both(&repo).1, 0);
    repo.git(&[
        "-c",
        "index.skipHash=true",
        "update-index",
        "--index-version",
        "2",
    ]);
    put(&repo, "deep/one/other.txt", "no hash\n");
    repo.git(&["-c", "index.skipHash=true", "add", "-A"]);
    assert_eq!(both(&repo).1, 0);
    repo.git(&["fsck", "--no-dangling"]);
}

// 库拿不准的索引交给 git，结果（包括报错）照旧：空的、有冲突的、只登记了要加
// 的（git add -N）、分成两个文件的、指着不存在的文件的。
#[test]
fn an_index_out_of_the_ordinary_is_left_to_git() {
    if library_is_off() {
        return;
    }
    let left_to_git = |repo: &Repo, what: &str| {
        let (said, gits) = both(repo);
        assert_eq!(gits, 1, "{what}: {said}");
        said
    };
    let repo = Repo::new("write-tree-odd");
    repo.commit("one");
    repo.git(&["read-tree", "--empty"]);
    let said = left_to_git(&repo, "empty");
    assert_eq!(said, "\"4b825dc642cb6eb9a060e54bf8d69288fbee4904\"");
    repo.git(&["reset", "-q"]);

    put(&repo, "later.txt", "later\n");
    repo.git(&["add", "-N", "later.txt"]);
    left_to_git(&repo, "intent to add");
    repo.git(&["reset", "-q"]);

    let blob = repo.git(&["rev-parse", "HEAD:f.txt"]);
    let stages = format!("100644 {blob} 1\tf.txt\n100644 {blob} 2\tf.txt\n");
    repo.git(&["update-index", "--force-remove", "f.txt"]);
    let mut git = std::process::Command::new("git")
        .args(["update-index", "--index-info"])
        .current_dir(repo.dir())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", &repo.root)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    git.stdin
        .take()
        .unwrap()
        .write_all(stages.as_bytes())
        .unwrap();
    assert!(git.wait().unwrap().success());
    assert!(left_to_git(&repo, "unmerged").starts_with("error"));
    repo.git(&["reset", "-q", "--hard"]);

    let missing = "0123456789abcdef0123456789abcdef01234567";
    cacheinfo(&repo, "100644", missing, "missing.txt");
    assert!(left_to_git(&repo, "missing file").starts_with("error"));
    repo.git(&["reset", "-q"]);

    repo.git(&["update-index", "--split-index"]);
    put(&repo, "split.txt", "split\n");
    repo.git(&["add", "-A"]);
    left_to_git(&repo, "split index");
}

// 树已经在库里时不再写；没在的才写进去，git 读得出来。
#[test]
fn only_what_is_not_stored_is_written() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("write-tree-stored");
    repo.commit("one");
    put(&repo, "d/new.txt", "new\n");
    repo.git(&["add", "-A"]);
    let lib = repo.open(How::Library);
    let index = copy_index(&repo, "lib-index");
    let objects = || count_objects(&repo.dir().join(".git/objects"));
    let before = objects();
    let tree = lib.write_tree(index.to_str().unwrap()).unwrap();
    assert_eq!(objects(), before + 2, "the root and d/");
    assert_eq!(repo.git(&["write-tree"]), tree);
    assert_eq!(lib.write_tree(index.to_str().unwrap()).unwrap(), tree);
    assert_eq!(objects(), before + 2, "nothing written twice");
    assert_eq!(repo.git(&["cat-file", "-t", &tree]), "tree");
    assert_eq!(lib.started(), 0);
}

fn count_objects(dir: &Path) -> usize {
    let mut n = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name.len() == 2 && entry.path().is_dir() {
            n += fs::read_dir(entry.path()).unwrap().count();
        }
    }
    n
}

#[test]
fn plain_index_compares_actual_entries_without_writing() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("read-index");
    put(&repo, "a/b", "nested");
    put(&repo, "a.txt", "sibling");
    repo.commit("base");
    let head = repo.git(&["rev-parse", "HEAD^{tree}"]);
    let git = repo.open(How::Library);
    let bytes = || fs::read(repo.dir().join(".git/index")).unwrap();
    let clean = git.plain_index(&bytes()).unwrap();
    assert!(clean.matches_tree(&head));
    assert_eq!(
        clean.paths().collect::<Vec<_>>(),
        [b"a.txt".as_slice(), b"a/b", b"f.txt"]
    );
    assert!(repo.open(How::Program).plain_index(&bytes()).is_none());

    repo.git(&["update-index", "--chmod=+x", "a/b"]);
    let staged = git.plain_index(&bytes()).unwrap();
    let objects = || count_objects(&repo.dir().join(".git/objects"));
    let before = objects();
    assert!(!staged.matches_tree(&head));
    assert_eq!(objects(), before);
    assert!(staged.matches_tree(&repo.git(&["write-tree"])));
    assert_eq!(git.started(), 0);
}

#[test]
fn index_flags_unknown_extensions_and_corruption_stay_with_git() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("index-extensions");
    repo.commit("base");
    let git = repo.open(How::Library);
    let bytes = || fs::read(repo.dir().join(".git/index")).unwrap();
    let mut data = bytes();
    data[12] ^= 1;
    assert!(git.plain_index(&data).is_none());
    data.truncate(data.len() - 20);
    data.extend_from_slice(b"XTRA\0\0\0\0");
    let mut digest = gix::hash::hasher(gix::hash::Kind::Sha1);
    digest.update(&data);
    data.extend_from_slice(digest.try_finalize().unwrap().as_bytes());
    assert!(git.plain_index(&data).is_none());
    repo.git(&["update-index", "--assume-unchanged", "f.txt"]);
    assert!(git.plain_index(&bytes()).is_none());
    repo.git(&["update-index", "--no-assume-unchanged", "f.txt"]);
    repo.git(&["update-index", "--split-index"]);
    assert!(git.plain_index(&bytes()).is_none());
}
