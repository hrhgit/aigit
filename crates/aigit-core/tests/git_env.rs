//! Repository discovery, git configuration (global, included, per-worktree),
//! and unusual repository formats left to git (docs/core/acceptance/README.md #25,
//! docs/core/platforms.md).

use crate::common::{How, MAIN, Repo, library_is_off, text};
use aigit_core::Git;
use std::fs;
#[cfg(windows)]
use std::process::Command;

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

// 每一项配置，不管设在仓库里还是仓库外面（用户的、整台机器的、git 安装目录里的）：库读到的和 git 读到的一样。
#[test]
fn every_configuration_key_reads_the_same() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("config-everywhere");
    repo.commit("one");
    // macOS installations may enable a system credential helper. Keep the
    // parity check independent of that machine-wide integration while still
    // exercising an explicitly present, empty config value.
    repo.git(&["config", "credential.helper", ""]);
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
    // Objects and refs are read inside all the same. A ref is not made
    // inside: whether a history is kept of it, and under whose name, is
    // configuration.
    let own = "refs/aigit/t/own";
    let before = lib.started();
    assert!(lib.has_library());
    assert_eq!(lib.rev(MAIN).unwrap(), Some(one.clone()));
    assert_eq!(lib.started(), before);
    assert_eq!(
        lib.update_ref(own, &one, None, None).unwrap(),
        aigit_core::RefUpdate::Moved
    );
    assert_eq!(lib.started() - before, 1);
    assert_eq!(lib.rev(own).unwrap(), Some(one.clone()));
    lib.delete_ref(own);
    // Nor is it said from here where the repository is: that it has no work
    // tree of its own is configuration, too.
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

    // Ordinary again: answered inside again, refs made inside again.
    lib.rest();
    let before = lib.started();
    assert_eq!(same("nothing set any more")[..3], ["", "", ""]);
    assert_eq!(
        lib.update_ref(own, &one, None, None).unwrap(),
        aigit_core::RefUpdate::Moved
    );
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

// 大量输入同时产生大量输出时（超过管道缓冲），exec_input 并发读写不死锁。
#[test]
fn exec_input_streams_large_stdin_and_stdout_without_deadlock() {
    let repo = Repo::new("exec-input-pipe");
    fs::write(repo.dir().join(".gitignore"), "ignored/\n").unwrap();
    let count = 3_000usize;
    let mut input = Vec::with_capacity(count * 110);
    for i in 0..count {
        let path = format!("ignored/{:0>80}/file_{i:04}.tmp", "a");
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    assert!(input.len() > 256 * 1024);

    let dir = repo.dir();
    let (tx, rx) = std::sync::mpsc::channel();
    let bytes = input.clone();
    std::thread::spawn(move || {
        let git = Git::new(dir.join(".git")).only_git().at(&dir);
        let res = git.exec_input(&["check-ignore", "--stdin", "-z"], &[], Some(&bytes));
        let _ = tx.send(res);
    });
    let out = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("exec_input deadlocked on large stdin/stdout")
        .unwrap();
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(out.stdout.as_bytes(), input.as_slice());

    // Early exit without draining stdin hits BrokenPipe and still returns cleanly.
    let git = repo.open(How::Program).at(&repo.dir());
    let early = git.exec_input(&["--version"], &[], Some(&input)).unwrap();
    assert_eq!(early.code, 0);
}

// 读配置时，退出码 0 返回值、1 视为未配置，其它退出码（如损坏的 .git/config）必须报错而不是静默放行。
#[test]
fn config_and_config_all_surface_git_errors() {
    let repo = Repo::new("config-exit-codes");
    repo.git(&["config", "--add", "aigit.preLand", "first"]);
    repo.git(&["config", "--add", "aigit.preLand", "second"]);

    for how in [How::Program, How::Library] {
        if how == How::Library && library_is_off() {
            continue;
        }
        let git = repo.open(how);
        assert_eq!(
            git.config("aigit.preLand").unwrap().as_deref(),
            Some("second")
        );
        assert_eq!(
            git.config_all("aigit.preLand").unwrap(),
            vec!["first".to_string(), "second".to_string()]
        );
        assert_eq!(git.config("aigit.unsetKey").unwrap(), None);
        assert!(git.config_all("aigit.unsetKey").unwrap().is_empty());
    }

    // An empty value clears the ones before it, as for git's `credential.helper`.
    repo.git(&["config", "--add", "aigit.preLand", ""]);
    for third in [None, Some("third")] {
        if let Some(third) = third {
            repo.git(&["config", "--add", "aigit.preLand", third]);
        }
        for how in [How::Program, How::Library] {
            if how == How::Library && library_is_off() {
                continue;
            }
            let all = repo.open(how).config_all("aigit.preLand").unwrap();
            assert_eq!(all, third.into_iter().collect::<Vec<_>>());
        }
    }

    // Corrupt .git/config causes git config to exit 128.
    let cfg = repo.dir().join(".git/config");
    let before = fs::read_to_string(&cfg).unwrap();
    fs::write(&cfg, format!("{before}\n[broken\n")).unwrap();

    for how in [How::Program, How::Library] {
        if how == How::Library && library_is_off() {
            continue;
        }
        let git = repo.open(how);
        let err_one = git.config("aigit.preLand").unwrap_err();
        assert_eq!(err_one.code, "git", "{how:?}: {err_one}");
        let err_all = git.config_all("aigit.preLand").unwrap_err();
        assert_eq!(err_all.code, "git", "{how:?}: {err_all}");
    }
}

// #13：存在 .git/shallow 的浅克隆仓库里，内置库应退回 git 命令行，避免越过浅边界读旧提交和 notes。
#[test]
fn shallow_repo_falls_back_to_git_for_history_and_notes() {
    let repo = Repo::new("shallow-fallback");
    let c1 = repo.commit("c1");
    let c2 = repo.commit("c2");
    let c3 = repo.commit("c3");
    repo.git(&[
        "notes",
        "--ref=refs/notes/aigit",
        "add",
        "-m",
        "old note",
        &c1,
    ]);
    fs::write(repo.dir().join(".git/shallow"), format!("{c2}\n")).unwrap();

    let prog = repo.open(How::Program);
    let lib = repo.open(How::Library);
    assert_eq!(
        lib.first_parent_notes(&c3, "refs/notes/aigit", 10).unwrap(),
        prog.first_parent_notes(&c3, "refs/notes/aigit", 10)
            .unwrap()
    );
    assert!(
        lib.first_parent_notes(&c3, "refs/notes/aigit", 10)
            .unwrap()
            .is_empty()
    );
    let lib_log: Vec<String> = lib
        .log_first_parent(None, &c3)
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    let prog_log: Vec<String> = prog
        .log_first_parent(None, &c3)
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(lib_log, prog_log);
    assert_eq!(lib_log, vec![c2.clone(), c3.clone()]);
    assert_eq!(
        lib.is_ancestor(&c1, &c3).unwrap(),
        prog.is_ancestor(&c1, &c3).unwrap()
    );
    assert!(!lib.is_ancestor(&c1, &c3).unwrap());
    assert_eq!(
        lib.merge_base(&c1, &c3).unwrap(),
        prog.merge_base(&c1, &c3).unwrap()
    );
}
