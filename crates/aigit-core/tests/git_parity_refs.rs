//! Parity between the in-process git library and spawning git for ref hooks,
//! crossing histories, `merge_rules`, `tree_paths_present`, and `packed-refs`
//! updates (docs/core/acceptance/workdir-and-branch.md #25, docs/core/platforms.md).
mod common;

use common::{How, Repo, library_is_off, said, text};
use std::fs;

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

    fs::remove_file(&hook).unwrap();
    assert_eq!(made("refs/aigit/t/3"), 0);
    let elsewhere = repo.root.join("hooks-elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    repo.git(&["config", "core.hooksPath", &text(&elsewhere)]);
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
            let message = format!("graph {graph} commit {n}\n");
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

    assert_eq!(
        lib.merge_rules(true).unwrap(),
        program.merge_rules(true).unwrap()
    );
    assert_eq!(lib.started(), 0);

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

    fs::write(&global_attrs, "*.bin binary\nf.txt -merge\n").unwrap();
    lib.rest();
    program.rest();
    let lib_rules2 = lib.merge_rules(true).unwrap();
    assert_ne!(lib_rules2, lib_rules);
    assert_eq!(lib_rules2, program.merge_rules(true).unwrap());

    let cur = fs::read_to_string(&cfg).unwrap();
    fs::write(&cfg, format!("{cur}\n[core]\n\tattributesFile =\n")).unwrap();
    lib.rest();
    program.rest();
    let lib_rules3 = lib.merge_rules(true).unwrap();
    assert_ne!(lib_rules3, lib_rules2);
    assert_eq!(lib_rules3, program.merge_rules(true).unwrap());

    let cur = fs::read_to_string(&cfg).unwrap();
    fs::write(&cfg, format!("{cur}\n[merge]\n\trenormalize\n")).unwrap();
    lib.rest();
    program.rest();
    assert_eq!(
        lib.merge_rules(true).unwrap(),
        program.merge_rules(true).unwrap()
    );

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
            fs::write(gitdir.join("config.worktree"), "").unwrap();
        }
        let lib = repo.open(How::Library);

        repo.git(&["pack-refs", "--all", "--prune"]);
        let packed = gitdir.join("packed-refs");
        assert!(packed.is_file());
        assert!(!gitdir.join("refs/heads/main").exists());
        assert_eq!(
            lib.head_in(&gitdir),
            Some((two.clone(), Some("refs/heads/main".to_string()))),
            "{name}"
        );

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

        fs::remove_file(&packed).unwrap();
        assert_eq!(
            lib.head_in(&gitdir),
            None,
            "{name}: stale packed-refs cache survived deletion"
        );
        assert_eq!(lib.started(), 0, "{name}: answered inside gix");
    }
}
