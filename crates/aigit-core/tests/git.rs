//! The git that stays running to answer questions must never say anything a
//! git started for that one question would not say.
use aigit_core::Git;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Repo {
    root: PathBuf,
}

impl Repo {
    fn new(name: &str) -> Repo {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("aigit-git-test-{}-{n}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("repo")).unwrap();
        let config = "[user]\n\tname = tester\n\temail = tester@example.invalid\n[init]\n\tdefaultBranch = main\n";
        fs::write(root.join("gitconfig"), config).unwrap();
        let repo = Repo { root };
        repo.git(&["init", "-q", "-b", "main"]);
        repo
    }

    fn dir(&self) -> PathBuf {
        self.root.join("repo")
    }

    /// Another git process, as any other program on the machine would start one.
    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(self.dir())
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    fn commit(&self, text: &str) -> String {
        fs::write(self.dir().join("f.txt"), format!("{text}\n")).unwrap();
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", text]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn open(&self, how: How) -> Git {
        let git = Git::new(self.dir().join(".git"));
        match how {
            How::Program => git.only_git(),
            How::Library => git,
        }
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

const MAIN: &str = "refs/heads/main";

/// Who answers: the git program (one that stays running, and one started
/// per question where that one cannot be asked), or the library inside
/// this process.
#[derive(Clone, Copy, Debug, PartialEq)]
enum How {
    Program,
    Library,
}

const BOTH: [How; 2] = [How::Program, How::Library];

/// The whole suite is also run with the library switched off for every
/// aigit (`AIGIT_NO_LIB`). There is no library to test then.
fn library_is_off() -> bool {
    std::env::var_os("AIGIT_NO_LIB").is_some()
}

/// The questions so far went where the test means them to go.
fn answering(git: &Git, how: How) -> bool {
    match how {
        How::Program => git.has_running_git(),
        How::Library => git.has_library() && !git.has_running_git(),
    }
}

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
        "the questions go to the git that stays"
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
    assert_eq!(git.rev("refs/aigit/x/1").unwrap(), Some(four));
    repo.git(&["update-ref", "-d", "refs/heads/side"]);
    assert_eq!(git.rev("refs/heads/side").unwrap(), None);
    assert!(
        answering(&git, how),
        "nothing here was a reason to give it up"
    );
}

// 常驻的 git 启动之后才产生的对象（松散的、打进包里的）都找得到。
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

    // These would be two questions on the pipe, or none: they never go there.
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
    assert!(!git.has_running_git());
    let two = repo.commit("two");
    assert_eq!(git.rev(MAIN).unwrap(), Some(two.clone()));
    assert!(answering(&git, how));
    assert_eq!(git.merge_base(&one, &two).unwrap(), Some(one.clone()));
    assert!(git.is_ancestor(&one, &two).unwrap());
    assert!(!git.is_ancestor(&two, &one).unwrap());
}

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

/// What a question was answered with, in a form that can be compared.
fn said<T: std::fmt::Debug>(answer: aigit_core::Result<T>) -> String {
    match answer {
        Ok(answer) => format!("{answer:?}"),
        Err(e) => format!("error {}", e.code),
    }
}

fn logged(answer: aigit_core::Result<Vec<aigit_core::git::Logged>>) -> String {
    said(answer.map(|commits| {
        let each = |c: aigit_core::git::Logged| (c.id, c.parent, c.message);
        commits.into_iter().map(each).collect::<Vec<_>>()
    }))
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
            let (ours, theirs) = (lib.changed(a, b), program.changed(a, b));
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

    // What is not there, or is something else, or is listed by more than one line of history.
    let absent = "0".repeat(40);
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

/// The history kept of a ref: per line the two ids with who moved it, and
/// the note (without the time, which differs).
fn history(repo: &Repo, name: &str) -> Vec<(String, Option<String>)> {
    let text = fs::read_to_string(repo.dir().join(".git/logs").join(name)).unwrap_or_default();
    let line = |line: &str| {
        let (moved, rest) = line.split_once("> ").unwrap();
        let note = rest.split_once('\t').map(|(_, note)| note.to_string());
        (moved.to_string(), note)
    };
    text.lines().map(line).collect()
}

// 库写的提交和 git 写的是同一个编号；移动、删除引用的结果一样，留下的记录也一样。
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

    let before = lib.started();
    for (git, branch, own) in [
        (&lib, "refs/heads/by-library", "refs/aigit/t/library"),
        (&program, "refs/heads/by-program", "refs/aigit/t/program"),
    ] {
        assert!(git.update_ref(branch, &one, None).unwrap(), "made");
        assert!(
            git.update_ref(branch, &two, Some(&one)).unwrap(),
            "from where it is"
        );
        assert!(
            !git.update_ref(branch, &three, Some(&one)).unwrap(),
            "not from where it is not"
        );
        assert_eq!(repo.git(&["rev-parse", branch]), two);
        assert!(
            git.update_ref(branch, &one, None).unwrap(),
            "wherever it is"
        );
        assert_eq!(repo.git(&["rev-parse", branch]), one);

        assert!(git.update_ref(own, &three, None).unwrap());
        assert_eq!(repo.git(&["rev-parse", own]), three);
        git.delete_ref(own);
        assert_eq!(git.rev(own).unwrap(), None);
        // The same when it is in the packed list.
        assert!(git.update_ref(own, &two, None).unwrap());
        repo.git(&["pack-refs", "--all", "--prune"]);
        assert_eq!(git.rev(own).unwrap(), Some(two.clone()));
        git.delete_ref(own);
        assert_eq!(git.rev(own).unwrap(), None);
        assert!(!repo.git(&["for-each-ref"]).contains(own));
        git.delete_ref(own); // not there: nothing happens
    }
    // A git confirmed what was not done or not there: the move from where
    // the branch was not, and twice that the ref is gone.
    assert_eq!(lib.started() - before, 3);
    let (ours, theirs) = (
        history(&repo, "refs/heads/by-library"),
        history(&repo, "refs/heads/by-program"),
    );
    assert_eq!(ours.len(), 3);
    assert_eq!(
        format!("{ours:?}"),
        format!("{theirs:?}").replace("by-program", "by-library")
    );
    assert!(history(&repo, "refs/aigit/t/library").is_empty());

    // The branch HEAD is on: moving it also adds to the history of HEAD. That is git's to do.
    let before = (lib.started(), history(&repo, "HEAD").len());
    assert!(lib.update_ref(MAIN, &two, Some(&three)).unwrap());
    assert_eq!(lib.started() - before.0, 1);
    assert_eq!(history(&repo, "HEAD").len() - before.1, 1);
}
