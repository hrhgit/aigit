//! Parity between the in-process git library and spawning git for reads,
//! non-UTF-8 paths, writing commits and refs, ref hooks, and crossing histories
//! (docs/core/acceptance.md #25, docs/core/platforms.md).
mod common;

use common::{How, MAIN, Repo, library_is_off, logged, said, text};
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
            let (l_hit, l_log) = lib.log_first_parent_or_all(a, b).unwrap();
            let (p_hit, p_log) = program.log_first_parent_or_all(a, b).unwrap();
            assert_eq!(l_hit, p_hit, "or_all hit {pair}");
            assert_eq!(logged(Ok(l_log)), logged(Ok(p_log)), "or_all log {pair}");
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
    let absent = "0".repeat(40);
    // Missing/GC'd `from` commit still resolves in one pass inside gix with zero git spawns.
    let (l_hit, l_log) = lib.log_first_parent_or_all(&absent, &commits[0]).unwrap();
    let (p_hit, p_log) = program
        .log_first_parent_or_all(&absent, &commits[0])
        .unwrap();
    assert!(!l_hit && !p_hit);
    assert_eq!(logged(Ok(l_log)), logged(Ok(p_log)));
    assert_eq!(lib.started(), 0, "all of this is answered inside");
    assert!(program.started() > 100);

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

// 仓库装了 git 在引用变动时会叫的 hook：新建引用也交给 git，hook 照样被叫到。
#[test]
fn a_repository_with_a_hook_on_refs_has_them_made_by_git() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("ref-hook");
    let one = repo.commit("one");
    let gitdir = repo.dir().join(".git");
    let lib = repo.open(How::Library);
    // How many gits it took to make the ref.
    let made = |name: &str| {
        let before = lib.started();
        assert_eq!(
            lib.update_ref(name, &one, None, None).unwrap(),
            aigit_core::RefUpdate::Moved
        );
        assert_eq!(repo.git(&["rev-parse", name]), one);
        lib.started() - before
    };
    assert_eq!(made("refs/aigit/t/1"), 0, "nothing in the way");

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
    assert_eq!(made("refs/aigit/t/2"), 1, "by a git");
    let told = fs::read_to_string(&seen).unwrap_or_default();
    assert_eq!(told.matches("committed").count(), 1, "{told}");

    // Hooks kept somewhere else: the library does not look there.
    fs::remove_file(&hook).unwrap();
    assert_eq!(made("refs/aigit/t/3"), 0);
    let elsewhere = repo.root.join("hooks-elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    repo.git(&["config", "core.hooksPath", &text(&elsewhere)]);
    // The library reads the configuration when it opens the repository,
    // which is once per command, and again after a rest.
    lib.rest();
    assert_eq!(made("refs/aigit/t/4"), 1);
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
                let (ours, theirs) = (
                    lib.is_first_parent_ancestor(a, b),
                    program.is_first_parent_ancestor(a, b),
                );
                assert_eq!(said(ours), said(theirs), "graph {graph} fp: {a} {b}");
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

// merge_rules：gix 和 git CLI 对大小写、子节、多行值、覆盖、info/attributes、隐式键产出完全一致的规范指纹；
// 坏配置文件返回错误而不是静默当空。
#[test]
fn merge_rules_matches_between_library_and_program() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("merge-rules-parity");
    repo.commit("one");
    let (lib, program) = (repo.open(How::Library), repo.open(How::Program));

    // Empty rules match with zero git spawns on lib.
    assert_eq!(
        lib.merge_rules(true).unwrap(),
        program.merge_rules(true).unwrap()
    );
    assert_eq!(lib.started(), 0);

    // Mixed casing, dotted subsection, quoted/escaped multiline values, overrides, empty value,
    // diff/core merge-affecting keys, info/attributes, and core.attributesFile.
    let global_attrs = repo.root.join("global-attrs");
    fs::write(&global_attrs, "*.bin binary\nf.txt merge=union\n").unwrap();
    let cfg = repo.dir().join(".git/config");
    let existing = fs::read_to_string(&cfg).unwrap();
    let extra = format!(
        "\n[MERGE]\n\tDefault = first\n\tconflictStyle = zdiff3\n\tverbosity =\n\
         [merge]\n\tdefault = My.Driver\n\
         [merge \"My.Driver\"]\n\tDriver = my-tool \"%A\" \"%O\" \"%B\"\n\tName = \"line1\\nline2\"\n\
         [DIFF]\n\tRenames = false\n\tRenameLimit = 42\n\tAlgorithm = histogram\n\
         [CORE]\n\tAutoCRLF = input\n\tEOL = lf\n\tAttributesFile = {}\n",
        global_attrs.display()
    );
    fs::write(&cfg, format!("{existing}{extra}")).unwrap();
    let attrs = repo.dir().join(".git/info/attributes");
    fs::create_dir_all(attrs.parent().unwrap()).unwrap();
    fs::write(&attrs, "*.lock merge=union\n").unwrap();
    lib.rest();
    program.rest();

    let before = lib.started();
    let lib_rules = lib.merge_rules(true).unwrap();
    let prog_rules = program.merge_rules(true).unwrap();
    assert_eq!(lib_rules, prog_rules);
    assert_eq!(
        lib.started(),
        before,
        "canonical merge rules read inside gix"
    );

    // Mutating global attributes file changes merge_rules in both gix and CLI.
    fs::write(&global_attrs, "*.bin binary\nf.txt -merge\n").unwrap();
    lib.rest();
    program.rest();
    let lib_rules2 = lib.merge_rules(true).unwrap();
    assert_ne!(lib_rules2, lib_rules);
    assert_eq!(lib_rules2, program.merge_rules(true).unwrap());

    // Empty `core.attributesFile` disables global attributes file cleanly.
    let cur = fs::read_to_string(&cfg).unwrap();
    fs::write(&cfg, format!("{cur}\n[core]\n\tattributesFile =\n")).unwrap();
    lib.rest();
    program.rest();
    let lib_rules3 = lib.merge_rules(true).unwrap();
    assert_ne!(lib_rules3, lib_rules2);
    assert_eq!(lib_rules3, program.merge_rules(true).unwrap());

    // A key with no value is read in process too (as `None`, the way
    // `git config --null` prints it), and matches git's reading.
    let cur = fs::read_to_string(&cfg).unwrap();
    fs::write(&cfg, format!("{cur}\n[merge]\n\trenormalize\n")).unwrap();
    lib.rest();
    program.rest();
    assert_eq!(
        lib.merge_rules(true).unwrap(),
        program.merge_rules(true).unwrap()
    );

    // Broken git config surfaces an error instead of silently returning empty rules.
    fs::write(&cfg, "[merge \"unterminated\n\tdefault = x\n").unwrap();
    lib.rest();
    program.rest();
    assert!(program.merge_rules(true).is_err());
    assert!(lib.merge_rules(true).is_err());
}

// tree_paths_present：库和 git 进程按路径查 HEAD 树结果一致（含嵌套、缺失、目录名与特殊字符），库不起 git。
#[test]
fn tree_paths_present_matches_between_library_and_program() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("tree-paths-parity");
    fs::create_dir_all(repo.dir().join("dir/sub")).unwrap();
    fs::write(repo.dir().join("dir/sub/a.txt"), "a\n").unwrap();
    fs::write(repo.dir().join("with space.txt"), "s\n").unwrap();
    fs::write(repo.dir().join("glob[1].txt"), "g\n").unwrap();
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "seed"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let (lib, program) = (repo.open(How::Library), repo.open(How::Program));

    let ask = [
        "dir/sub/a.txt",
        "dir/sub",
        "dir",
        "with space.txt",
        "glob[1].txt",
        "missing.txt",
        "dir/sub/a.txt/nested",
    ];
    let ours = lib.tree_paths_present(&head, &ask).unwrap();
    let theirs = program.tree_paths_present(&head, &ask).unwrap();
    assert_eq!(ours, theirs);
    assert!(ours.contains("dir/sub/a.txt"));
    assert!(ours.contains("with space.txt"));
    assert!(ours.contains("glob[1].txt"));
    assert!(!ours.contains("dir"));
    assert!(!ours.contains("dir/sub"));
    assert!(!ours.contains("missing.txt"));
    assert_eq!(lib.started(), 0, "answered inside gix");
}

// #9: head_in 覆盖 head_read 与 Inside::head（带 config.worktree）两条路径，
// 每次刷新 packed-refs（含同一秒内重写，以及不写松散引用直接删除 packed-refs 的缓存清理）。
#[test]
fn head_in_sees_same_second_packed_refs_updates_and_deletions() {
    if library_is_off() {
        return;
    }
    for with_worktree_cfg in [false, true] {
        let name = if with_worktree_cfg {
            "head-packed-inside"
        } else {
            "head-packed-fast"
        };
        let repo = Repo::new(name);
        let one = repo.commit("one");
        let two = repo.commit("two");
        let gitdir = repo.dir().join(".git");
        if with_worktree_cfg {
            // Forces Git::head_read to return None so Git::head_in exercises Inside::head.
            fs::write(gitdir.join("config.worktree"), "").unwrap();
        }
        let lib = repo.open(How::Library);

        // Pack refs so main lives only in packed-refs (no loose ref).
        repo.git(&["pack-refs", "--all", "--prune"]);
        let packed = gitdir.join("packed-refs");
        assert!(packed.is_file());
        assert!(!gitdir.join("refs/heads/main").exists());
        assert_eq!(
            lib.head_in(&gitdir),
            Some((two.clone(), Some("refs/heads/main".to_string()))),
            "{name}"
        );

        // Rewrite packed-refs in-place with the exact same mtime pointing main back to `one`.
        let mtime = fs::metadata(&packed).unwrap().modified().unwrap();
        let content = fs::read_to_string(&packed).unwrap().replace(&two, &one);
        fs::write(&packed, content).unwrap();
        fs::File::options()
            .write(true)
            .open(&packed)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        assert_eq!(
            lib.head_in(&gitdir),
            Some((one.clone(), Some("refs/heads/main".to_string()))),
            "{name}"
        );

        // Delete packed-refs WITHOUT creating a loose ref: stale packed cache must be dropped.
        fs::remove_file(&packed).unwrap();
        assert_eq!(
            lib.head_in(&gitdir),
            None,
            "{name}: stale packed-refs cache survived deletion"
        );
        assert_eq!(lib.started(), 0, "{name}: answered inside gix");
    }
}
