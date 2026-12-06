//! The library inside this process must never say anything a git started
//! for that one question would not say.
use aigit_core::Git;
use std::fs;
use std::path::{Path, PathBuf};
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

    /// What a git started in `dir` prints, or `None` when it fails there.
    fn git_at(&self, dir: &Path, args: &[&str]) -> Option<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .env("HOME", &self.root)
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        let printed = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
        out.status.success().then_some(printed)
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

/// Who answers: the git program, one started per question, or the library
/// inside this process.
#[derive(Clone, Copy, Debug, PartialEq)]
enum How {
    Program,
    Library,
}

const BOTH: [How; 2] = [How::Program, How::Library];

/// Whether the library itself writes the history kept of a branch or of
/// HEAD. Not on Windows, where it may take the machine's time zone for
/// another one than git does: there a git is started for every such move.
const HISTORY_INSIDE: bool = cfg!(not(windows));

/// The whole suite is also run with the library switched off for every
/// aigit (`AIGIT_NO_LIB`). There is no library to test then.
fn library_is_off() -> bool {
    std::env::var_os("AIGIT_NO_LIB").is_some()
}

/// The questions so far went where the test means them to go.
fn answering(git: &Git, how: How) -> bool {
    match how {
        How::Program => !git.has_library() && git.started() > 0,
        How::Library => git.has_library(),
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
    assert_eq!(git.rev("refs/aigit/x/1").unwrap(), Some(four));
    repo.git(&["update-ref", "-d", "refs/heads/side"]);
    assert_eq!(git.rev("refs/heads/side").unwrap(), None);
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

/// One line of the history kept of a ref: the two ids with who moved it,
/// the time zone, and the note. Not the second it was written in, which
/// differs from one writing to the next.
type Kept = (String, String, Option<String>);

fn history(repo: &Repo, name: &str) -> Vec<Kept> {
    history_at(&repo.dir().join(".git/logs").join(name))
}

fn history_at(file: &Path) -> Vec<Kept> {
    let text = fs::read_to_string(file).unwrap_or_default();
    let line = |line: &str| {
        let (moved, rest) = line.split_once("> ").unwrap();
        let (when, note) = match rest.split_once('\t') {
            Some((when, note)) => (when, Some(note.to_string())),
            None => (rest, None),
        };
        let (second, zone) = when.split_once(' ').unwrap();
        assert!(second.parse::<u64>().is_ok(), "{line}");
        (moved.to_string(), zone.to_string(), note)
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
    // the branch was not, and twice that the ref is gone. Where the history
    // of a branch is git's to write, the three moves that were done as well.
    let by_git = if HISTORY_INSIDE { 3 } else { 6 };
    assert_eq!(lib.started() - before, by_git);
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

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_string()
}

// 仓库在哪里：库找到的和 git 说的一字不差；git 说不是仓库的地方，库不回答。
#[test]
fn the_library_finds_the_repository_where_git_does() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("locate");
    repo.commit("one");
    let linked = repo.root.join("linked");
    repo.git(&["worktree", "add", "-q", "-b", "side", &text(&linked)]);
    let bare = repo.root.join("bare.git");
    repo.git(&["clone", "-q", "--bare", ".", &text(&bare)]);
    let nested = repo.dir().join("a/nested");
    for dir in [
        repo.dir().join("a/b"),
        linked.join("deep/er"),
        nested.clone(),
        repo.root.join("plain/dir"),
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    assert!(repo.git_at(&nested, &["init", "-q"]).is_some());
    // Per place: whether the library must have the answer there.
    #[allow(unused_mut)]
    let mut places = vec![
        (true, repo.dir()),
        (true, repo.dir().join("a/b")),
        (true, linked.clone()),
        (true, linked.join("deep/er")),
        (true, repo.dir().join(".git")), // where the program that works through the queue starts
        (true, nested.clone()),
        (false, repo.dir().join(".git/objects")),
        (false, repo.dir().join(".git/worktrees/linked")),
        (false, bare.clone()),
        (false, bare.join("refs")),
        (false, repo.root.join("plain/dir")),
        (false, repo.root.join("missing")),
        (false, repo.dir().join("f.txt")),
    ];
    #[cfg(unix)]
    {
        let link = repo.root.join("link");
        std::os::unix::fs::symlink(repo.dir().join("a"), &link).unwrap();
        places.push((true, link.clone()));
        places.push((true, link.join("b")));
    }
    #[cfg(windows)]
    {
        // A junction into the repository leads where a link does elsewhere.
        let link = repo.root.join("junction");
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(repo.dir().join("a"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        places.push((true, link.clone()));
        places.push((true, link.join("b")));
    }
    let mut answered = 0;
    for (must, place) in places {
        let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
        let common = repo.git_at(&place, &common);
        let gitdir = repo.git_at(&place, &["rev-parse", "--absolute-git-dir"]);
        let top = repo.git_at(&place, &["rev-parse", "--show-toplevel"]);
        match Git::around(&place).locate() {
            Some(found) => {
                assert_eq!(Some(found.common), common, "{place:?}");
                assert_eq!(Some(found.gitdir), gitdir, "{place:?}");
                assert_eq!(found.top, top, "{place:?}");
                answered += 1;
            }
            None => assert!(!must, "no answer in {place:?}"),
        }
    }
    assert!(answered >= 6);

    // Set up in an unusual way: left to git.
    repo.git(&["config", "core.worktree", &text(&repo.root.join("plain"))]);
    assert_eq!(Git::around(&repo.dir()).locate(), None, "core.worktree");
    repo.git(&["config", "--unset", "core.worktree"]);
    assert!(Git::around(&repo.dir()).locate().is_some());
    // A `.git` further down that is no repository: git stops there with an error.
    let broken = repo.dir().join("a/b");
    fs::write(broken.join(".git"), "gitdir: nowhere\n").unwrap();
    assert_eq!(Git::around(&broken).locate(), None);
    assert_eq!(
        repo.git_at(&broken, &["rev-parse", "--show-toplevel"]),
        None
    );
    // A handle that is to ask the program does not ask the library.
    assert_eq!(Git::around(&repo.dir()).only_git().locate(), None);
}

/// Move a HEAD to the first commit from the second; whether it was done.
type Move<'a> = dyn Fn(&str, &str) -> bool + 'a;

// 移动工作目录的 HEAD：库做的和 git update-ref 做的结果一样，HEAD 和分支两处留下的记录也一样。
#[test]
fn the_library_moves_a_head_as_git_does() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("heads");
    repo.git(&["config", "user.name", "tester"]);
    repo.git(&["config", "user.email", "tester@example.invalid"]);
    let one = repo.commit("one");
    let two = repo.commit("two");
    let three = repo.commit("three");
    repo.git(&["reset", "-q", "--hard", &one]);
    let (on_branch, on_none) = (repo.root.join("on-branch"), repo.root.join("on-none"));
    let add = ["worktree", "add", "-q"];
    repo.git(&[&add[..], &["-b", "aigit/w", &text(&on_branch), &one]].concat());
    repo.git(&[&add[..], &["--detach", &text(&on_none), &one]].concat());
    let common = PathBuf::from(repo.git(&["rev-parse", "--absolute-git-dir"]));
    let lib = Git::new(&common);
    let note = "aigit sync";
    let cases = [
        (repo.dir(), Some(MAIN)),
        (on_branch, Some("refs/heads/aigit/w")),
        (on_none, None),
    ];
    for (dir, branch) in cases {
        let at = |dir: &Path, args: &[&str]| repo.git_at(dir, args);
        let gitdir = PathBuf::from(at(&dir, &["rev-parse", "--absolute-git-dir"]).unwrap());
        let head_log = gitdir.join("logs/HEAD");
        let branch_log = branch.map(|b| common.join("logs").join(b));
        let kept = || {
            let of_branch = branch_log.as_deref().map(history_at);
            (history_at(&head_log), of_branch.unwrap_or_default())
        };
        let by_library = |to: &str, from: &str| {
            let moved = lib.move_head_in(&gitdir, branch, to, from, note);
            moved.is_some()
        };
        let by_program = |to: &str, from: &str| {
            let args = match branch {
                Some(b) => vec!["update-ref", "-m", note, b, to, from],
                None => vec!["update-ref", "--no-deref", "-m", note, "HEAD", to, from],
            };
            at(&dir, &args).is_some()
        };
        if !HISTORY_INSIDE {
            assert!(!by_library(&two, &one), "left to git");
            assert_eq!(at(&dir, &["rev-parse", "HEAD"]), Some(one.clone()));
            continue;
        }
        let ways: [&Move; 2] = [&by_library, &by_program];
        let mut written = vec![];
        for moved in ways {
            let before = kept();
            assert!(moved(&two, &one), "{dir:?}");
            assert!(!moved(&three, &one), "not from where it is not");
            assert_eq!(at(&dir, &["rev-parse", "HEAD"]), Some(two.clone()));
            assert!(moved(&three, &two));
            assert!(moved(&one, &three), "backwards as well");
            assert_eq!(at(&dir, &["rev-parse", "HEAD"]), Some(one.clone()));
            // HEAD is on the branch it was on, or still on none.
            let on = at(&dir, &["symbolic-ref", "-q", "HEAD"]);
            assert_eq!(on.as_deref(), branch);
            if let Some(branch) = branch {
                assert_eq!(repo.git(&["rev-parse", branch]), one);
            }
            let after = kept();
            written.push((
                after.0[before.0.len()..].to_vec(),
                after.1[before.1.len()..].to_vec(),
            ));
        }
        assert_eq!(written[0].0.len(), 3, "{dir:?}: {written:?}");
        assert_eq!(written[0].1.len(), if branch.is_some() { 3 } else { 0 });
        assert_eq!(written[0], written[1], "{dir:?}");
        // What the caller believes about the branch must be what is there.
        let other = if branch.is_some() { None } else { Some(MAIN) };
        let moved = lib.move_head_in(&gitdir, other, &two, &one, note);
        assert!(moved.is_none());
        assert_eq!(at(&dir, &["rev-parse", "HEAD"]), Some(one.clone()));
    }
    assert_eq!(lib.started(), 0, "moved inside");
}

// 哪些检出在某个分支上：库答的就是 git 说的那些目录。
#[test]
fn the_library_lists_the_checkouts_on_a_branch() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("checkouts");
    let one = repo.commit("one");
    let (w1, w2) = (repo.root.join("w1"), repo.root.join("w2"));
    let add = ["worktree", "add", "-q"];
    repo.git(&[&add[..], &["-b", "aigit/w1", &text(&w1), &one]].concat());
    repo.git(&[&add[..], &["--detach", &text(&w2), &one]].concat());
    let common = PathBuf::from(repo.git(&["rev-parse", "--absolute-git-dir"]));
    let lib = Git::new(&common);
    // What git says about a checkout: its top, and its git directory.
    let says_git = |dir: &Path| {
        let top = repo.git_at(dir, &["rev-parse", "--show-toplevel"]).unwrap();
        let gitdir = repo.git_at(dir, &["rev-parse", "--absolute-git-dir"]);
        (top, fs::canonicalize(gitdir.unwrap()).unwrap())
    };
    let on = |branch: &str| -> Vec<(String, PathBuf)> {
        let found = lib.checkouts_on(branch).expect("answered inside");
        let same_spelling = |(top, gitdir)| (top, fs::canonicalize::<PathBuf>(gitdir).unwrap());
        found.into_iter().map(same_spelling).collect()
    };
    assert_eq!(on(MAIN), vec![says_git(&repo.dir())]);
    assert_eq!(on("refs/heads/aigit/w1"), vec![says_git(&w1)]);
    assert_eq!(on("refs/heads/nobody"), vec![]);
    // On no branch any more.
    repo.git(&["checkout", "-q", "--detach"]);
    assert_eq!(on(MAIN), vec![]);
    // The directory was taken away; git still has the work tree on its list.
    fs::remove_dir_all(&w1).unwrap();
    assert!(
        repo.git(&["worktree", "list", "--porcelain"])
            .contains("aigit/w1")
    );
    assert_eq!(on("refs/heads/aigit/w1"), vec![]);
    assert_eq!(lib.started(), 0, "answered inside");
    assert_eq!(repo.open(How::Program).checkouts_on(MAIN), None);
    // A repository without a work tree of its own has no checkout of what its HEAD names.
    let bare = repo.root.join("bare.git");
    repo.git(&["init", "-q", "--bare", "-b", "main", &text(&bare)]);
    assert_eq!(Git::new(&bare).checkouts_on(MAIN), Some(vec![]));
}

// 每一项配置，不管设在仓库里还是仓库外面（用户的、整台机器的、git 安装目录里的）：库读到的和 git 读到的一样。
#[test]
fn every_configuration_key_reads_the_same() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("config-everywhere");
    repo.commit("one");
    repo.git(&["config", "aigit.main", "main"]);
    repo.git(&["config", "--add", "aigit.twice", "first"]);
    repo.git(&["config", "--add", "aigit.twice", "second"]);
    // A file taken in from the middle of another: what it sets counts from there on.
    let own = repo.dir().join(".git/config");
    let taken = "[include]\n\tpath = extra.cfg\n[aigit]\n\tlater = after the file\n";
    fs::write(&own, fs::read_to_string(&own).unwrap() + taken).unwrap();
    let extra = "[aigit]\n\ttwice = from the file\n\tlater = from the file\n\tfile = yes\n";
    fs::write(repo.dir().join(".git/extra.cfg"), extra).unwrap();
    let (lib, program) = (repo.open(How::Library), repo.open(How::Program));
    // Every key that a git started here sees, wherever it is set. Nothing
    // tells this process to leave any of those places out.
    let listed = program.run(&["config", "--list", "--name-only", "-z"]);
    let listed = listed.unwrap();
    let mut keys: Vec<&str> = listed.split('\0').map(str::trim).collect();
    keys.retain(|key| !key.is_empty());
    keys.sort();
    keys.dedup();
    assert!(keys.contains(&"aigit.twice"), "{keys:?}");
    let mut differ = vec![];
    for key in &keys {
        let (inside, asked) = (lib.config(key).unwrap(), program.config(key).unwrap());
        if inside != asked {
            differ.push(format!("{key}: the library {inside:?}, git {asked:?}"));
        }
    }
    assert!(differ.is_empty(), "{differ:#?}");
    let read = |key: &str| lib.config(key).unwrap().unwrap_or_default();
    assert_eq!(read("aigit.twice"), "from the file");
    assert_eq!(read("aigit.later"), "after the file");
    assert_eq!(read("aigit.file"), "yes");
    assert_eq!(lib.config("aigit.unset").unwrap(), None);
    // What the library is told when it is opened (not to follow replacements)
    // is no configuration: git does not list it, and has nothing set for it.
    let replace = "core.useReplaceRefs";
    assert!(!keys.iter().any(|key| key.eq_ignore_ascii_case(replace)));
    assert_eq!(program.config(replace).unwrap(), None);
    assert_eq!(lib.config(replace).unwrap(), None);
    assert_eq!(lib.config("core.usereplacerefs").unwrap(), None);
    assert_eq!(lib.started(), 0, "answered inside");
    // Set by the user it is configuration like any other.
    repo.git(&["config", replace, "true"]);
    lib.rest();
    assert_eq!(lib.config(replace).unwrap().as_deref(), Some("true"));
    assert_eq!(program.config(replace).unwrap().as_deref(), Some("true"));
    assert_eq!(lib.started(), 0, "answered inside");
}

// 仓库装了 git 在引用移动时会叫的 hook：移动引用交给 git，hook 照样被叫到。
#[test]
fn a_repository_with_a_hook_on_refs_has_them_moved_by_git() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("ref-hook");
    repo.git(&["config", "user.name", "tester"]);
    repo.git(&["config", "user.email", "tester@example.invalid"]);
    let one = repo.commit("one");
    let two = repo.commit("two");
    repo.git(&["checkout", "-q", "-b", "work"]);
    let gitdir = repo.dir().join(".git");
    let lib = repo.open(How::Library);
    let own = "refs/aigit/t/hooked";
    let moves = |from: &str, to: &str| {
        let before = lib.started();
        assert!(lib.update_ref(own, to, None).unwrap());
        assert!(lib.update_ref(MAIN, to, Some(from)).unwrap());
        lib.delete_ref(own);
        // The branch HEAD is on goes from the second commit to the first.
        let inside = lib.move_head_in(&gitdir, Some("refs/heads/work"), &one, &two, "aigit sync");
        assert_eq!(
            inside.is_some(),
            repo.git(&["rev-parse", "refs/heads/work"]) == one
        );
        // Back, for the next round.
        repo.git(&["update-ref", "refs/heads/work", &two]);
        (lib.started() - before, inside.is_some())
    };
    // Where the history of a branch is git's to write, the branch is moved
    // by a git and HEAD not from here, hook or no hook.
    let plain = if HISTORY_INSIDE {
        (0, true)
    } else {
        (1, false)
    };
    assert_eq!(moves(&two, &one), plain, "nothing in the way");

    let hook = gitdir.join("hooks/reference-transaction");
    let seen = repo.root.join("seen");
    let script = format!(
        "#!/bin/sh\necho \"$1\" >> '{}'\n",
        text(&seen).replace('\\', "/")
    );
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(moves(&one, &two), (3, false), "each one by a git");
    let told = fs::read_to_string(&seen).unwrap_or_default();
    // The three by aigit, and the one that puts the branch back.
    assert_eq!(told.matches("committed").count(), 4, "{told}");

    // Hooks kept somewhere else: the library does not look there.
    fs::remove_file(&hook).unwrap();
    assert_eq!(moves(&two, &one), plain);
    let elsewhere = repo.root.join("hooks-elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    repo.git(&["config", "core.hooksPath", &text(&elsewhere)]);
    // The library reads the configuration when it opens the repository,
    // which is once per command, and again after a rest.
    lib.rest();
    assert_eq!(moves(&one, &two), (3, false));
}

// 历史交叉合并、共同祖先不止一个时：git 库选的和 git 选的是同一个；谁是谁的祖先也一样。
#[test]
fn histories_that_cross_meet_at_the_same_commit_either_way() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("crossing");
    repo.commit("one");
    let tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
    let (lib, program) = (repo.open(How::Library), repo.open(How::Program));
    let who = aigit_core::Ident {
        name: "tester".into(),
        email: "tester@example.invalid".into(),
    };
    // More of them when looking for a difference by hand.
    let graphs = std::env::var("AIGIT_TEST_GRAPHS").ok();
    let graphs: u64 = graphs.and_then(|n| n.parse().ok()).unwrap_or(3);
    let mut seed: u64 = 20_261_205;
    let mut below = |n: u64| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    let mut several = 0;
    for graph in 0..graphs {
        // Nine commits, each on up to three of the earlier ones, with times
        // that do not follow the order they were made in.
        let mut commits: Vec<String> = vec![];
        for n in 0..9u64 {
            let mut parents: Vec<String> = vec![];
            for _ in 0..below(4).min(n) {
                let parent = commits[below(n) as usize].clone();
                if !parents.contains(&parent) {
                    parents.push(parent);
                }
            }
            let parents: Vec<&str> = parents.iter().map(String::as_str).collect();
            let time = 1_700_000_000 + below(1000) as i64;
            let message = format!(
                "graph {graph} commit {n}
"
            );
            let made = program.commit_tree(&tree, &parents, &message, &who, time);
            commits.push(made.unwrap());
        }
        for a in &commits {
            for b in &commits {
                let (ours, theirs) = (lib.merge_base(a, b), program.merge_base(a, b));
                assert_eq!(said(ours), said(theirs), "graph {graph}: {a} {b}");
                let (ours, theirs) = (lib.is_ancestor(a, b), program.is_ancestor(a, b));
                assert_eq!(said(ours), said(theirs), "graph {graph}: {a} {b}");
            }
        }
        // How many pairs of the last four have more than one place to meet.
        for (i, a) in commits.iter().enumerate().skip(5) {
            for b in &commits[i + 1..] {
                let all = repo.git_at(&repo.dir(), &["merge-base", "--all", a, b]);
                several += usize::from(all.unwrap_or_default().lines().count() > 1);
            }
        }
    }
    assert!(several > 0, "the histories made here do cross");
    assert_eq!(lib.started(), 0, "answered inside");
}

// 配置随工作目录不同的仓库（按分支、按 git 目录带进来的文件，各工作目录自己的配置）：在哪个工作目录问，读到的就是 git 在那里读到的。
#[test]
fn configuration_that_differs_by_work_tree_reads_as_git_reads_it_there() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("config-per-tree");
    let one = repo.commit("one");
    let linked = repo.root.join("linked");
    repo.git(&["worktree", "add", "-q", "-b", "side", &text(&linked)]);
    for branch in ["main", "side"] {
        let file = repo.root.join(format!("{branch}.cfg"));
        fs::write(file, format!("[aigit]\n\tname = on {branch}\n")).unwrap();
    }
    let file = |branch: &str| text(&repo.root.join(format!("{branch}.cfg"))).replace('\\', "/");
    let (lib, program) = (repo.open(How::Library), repo.open(How::Program));
    // The name read in the main work tree, in the linked one and in
    // neither, and who records a version in each of the two.
    let names = |git: &Git| {
        let (main, side) = (git.at(&repo.dir()), git.at(&linked));
        let read = |git: &Git| git.config("aigit.name").unwrap().unwrap_or_default();
        [
            read(&main),
            read(&side),
            read(git),
            main.ident().name,
            side.ident().name,
        ]
    };
    let same = |why: &str| {
        lib.rest();
        let (inside, asked) = (names(&lib), names(&program));
        assert_eq!(inside, asked, "{why}");
        inside
    };
    let before = lib.started();
    assert_eq!(same("nothing set")[..3], ["", "", ""]);
    assert_eq!(lib.started(), before, "answered inside");

    // A file taken in by the branch that is checked out.
    repo.git(&["config", "includeIf.onbranch:main.path", &file("main")]);
    repo.git(&["config", "includeIf.onbranch:side.path", &file("side")]);
    let said = same("by branch");
    assert_eq!(said[..3], ["on main", "on side", "on main"]);
    assert_eq!(said[3..], ["on main", "on side"]);
    // Objects and refs are read inside all the same. A ref is not moved
    // inside: whether a history is kept of it, and under whose name, is
    // configuration.
    let own = "refs/aigit/t/own";
    let before = lib.started();
    assert!(lib.has_library());
    assert_eq!(lib.rev(MAIN).unwrap(), Some(one.clone()));
    assert_eq!(lib.started(), before);
    assert!(lib.update_ref(own, &one, None).unwrap());
    assert_eq!(lib.started() - before, 1);
    assert_eq!(lib.rev(own).unwrap(), Some(one.clone()));
    lib.delete_ref(own);
    // Nor is it said from here where the work trees are: that a repository
    // has none of its own is configuration, too.
    assert_eq!(lib.checkouts_on(MAIN), None);
    assert_eq!(Git::around(&linked).locate(), None);
    repo.git(&["config", "--remove-section", "includeIf.onbranch:main"]);
    repo.git(&["config", "--remove-section", "includeIf.onbranch:side"]);

    // By where the git directory is: the linked work tree has one of its own.
    let at = repo.git_at(&linked, &["rev-parse", "--absolute-git-dir"]);
    let section = format!("includeIf.gitdir:{}", at.unwrap());
    repo.git(&["config", &format!("{section}.path"), &file("side")]);
    let said = same("by git directory");
    if cfg!(unix) {
        assert_eq!(said[..3], ["", "on side", ""]);
    }
    repo.git(&["config", "--remove-section", &section]);

    // Written by hand, in letters of the other case.
    let config = repo.dir().join(".git/config");
    let before = fs::read_to_string(&config).unwrap();
    let by_hand = format!("[INCLUDEIF \"onbranch:side\"]\n\tPATH = {}\n", file("side"));
    fs::write(&config, format!("{before}{by_hand}")).unwrap();
    assert_eq!(same("by hand")[..3], ["", "on side", ""]);
    fs::write(&config, before).unwrap();

    // Configuration of each work tree's own.
    repo.git(&["config", "extensions.worktreeConfig", "true"]);
    let set = ["config", "--worktree", "aigit.name", "its own"];
    assert!(repo.git_at(&linked, &set).is_some());
    assert_eq!(same("each its own")[..3], ["", "its own", ""]);
    repo.git(&["config", "--unset", "extensions.worktreeConfig"]);

    // Ordinary again: answered inside again, refs moved inside again.
    lib.rest();
    let before = lib.started();
    assert_eq!(same("nothing set any more")[..3], ["", "", ""]);
    assert!(lib.update_ref(own, &one, None).unwrap());
    assert_eq!(lib.checkouts_on(MAIN).map(|found| found.len()), Some(1));
    assert!(Git::around(&linked).locate().is_some());
    assert_eq!(lib.started(), before);
}

// git 库不打开的仓库（工作目录设在别处、有嫁接文件、引用存成 reftable、对象用 SHA-256）：每个问题都起 git，答的照样对。
#[test]
fn repositories_out_of_the_ordinary_are_left_to_git() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("unusual");
    let one = repo.commit("one");
    let lib = repo.open(How::Library);
    let gitdir = repo.dir().join(".git");
    let ordinary = || {
        lib.rest();
        let before = lib.started();
        assert!(lib.has_library());
        assert_eq!(lib.rev(MAIN).unwrap(), Some(one.clone()));
        assert!(lib.head_in(&gitdir).is_some());
        assert_eq!(lib.started(), before);
    };
    let left_to_git = |why: &str| {
        lib.rest();
        let before = lib.started();
        assert!(!lib.has_library(), "{why}");
        assert_eq!(lib.rev(MAIN).unwrap(), Some(one.clone()), "{why}");
        assert_eq!(lib.head_in(&gitdir), None, "{why}");
        assert_eq!(lib.started() - before, 1, "{why}");
    };
    ordinary();
    let elsewhere = repo.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    let there = text(&elsewhere).replace('\\', "/");
    repo.git(&["config", "core.worktree", &there]);
    left_to_git("core.worktree");
    repo.git(&["config", "--unset", "core.worktree"]);
    ordinary();
    let grafts = gitdir.join("info/grafts");
    fs::create_dir_all(grafts.parent().unwrap()).unwrap();
    fs::write(&grafts, "").unwrap();
    left_to_git("info/grafts");
    fs::remove_file(&grafts).unwrap();
    ordinary();

    // Kinds a repository is made as. A git too old to make one has none to open either.
    let mut made = 0;
    for kind in ["--ref-format=reftable", "--object-format=sha256"] {
        let dir = repo.root.join(kind.trim_start_matches('-'));
        fs::create_dir_all(&dir).unwrap();
        if repo
            .git_at(&dir, &["init", "-q", "-b", "main", kind])
            .is_none()
        {
            continue;
        }
        made += 1;
        let commit = ["commit", "-q", "--allow-empty", "-m", "one"];
        assert!(repo.git_at(&dir, &commit).is_some(), "{kind}");
        let head = repo.git_at(&dir, &["rev-parse", "HEAD"]);
        let other = Git::new(dir.join(".git"));
        assert!(!other.has_library(), "{kind}");
        assert_eq!(other.rev(MAIN).unwrap(), head, "{kind}");
        assert_eq!(other.started(), 1, "{kind}");
    }
    assert!(made > 0, "this git makes neither kind");
}
