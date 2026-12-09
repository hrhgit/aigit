//! Parity and contract tests for consolidated `Git` abstractions:
//! `ident` (`--null` parity), `commit_raw`/`commit_info` resolved SHA,
//! `discover_repo` caching, `head_position`, `update_ref` CAS states, `last_reflog_message`,
//! `config_set`/`config_local_*`, and `empty_tree`.
mod common;

use aigit_core::Git;
use common::{How, Repo, library_is_off};
use std::fs;

#[test]
fn ident_matches_library_and_program_with_multiline_and_override() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("ident-parity");
    repo.git(&["config", "user.name", "line1\nline2"]);
    repo.git(&["config", "user.email", "first@example.invalid"]);
    repo.git(&["config", "--add", "aigit.email", "override@example.invalid"]);

    let (lib, program) = (repo.open(How::Library), repo.open(How::Program));
    assert_eq!(lib.ident(), program.ident());
    assert_eq!(lib.ident().name, "line1\nline2");
    assert_eq!(lib.ident().email, "override@example.invalid");
    assert_eq!(lib.started(), 0);
}

#[test]
fn commit_info_and_commit_raw_resolve_refs_and_tags_to_full_sha() {
    if library_is_off() {
        return;
    }
    let repo = Repo::new("commit-raw");
    let one = repo.commit("one");
    repo.git(&["tag", "-a", "-m", "v1", "v1", &one]);
    let tag_oid = repo.git(&["rev-parse", "v1"]);
    repo.git(&["update-ref", "refs/aigit/tagref", &tag_oid]);

    let (lib, program) = (repo.open(How::Library), repo.open(How::Program));
    for spec in ["refs/heads/main", "refs/aigit/tagref", tag_oid.as_str()] {
        let li = lib.commit_info(spec).unwrap();
        let pi = program.commit_info(spec).unwrap();
        assert_eq!(li.sha, one, "lib resolved sha for {spec}");
        assert_eq!(pi.sha, one, "program resolved sha for {spec}");
        assert_eq!(li.tree, pi.tree);
        assert_eq!(li.parents, pi.parents);
        assert_eq!(li.message, pi.message);

        let (ls, lb) = lib.commit_raw(spec).unwrap();
        let (ps, pb) = program.commit_raw(spec).unwrap();
        assert_eq!((ls, lb), (ps, pb), "commit_raw parity for {spec}");
    }
    assert_eq!(lib.started(), 0);
}

#[test]
fn discover_repo_caches_git_fallback_and_handles_bare_and_non_repo() {
    let repo = Repo::new("discover-cache");
    let _ = repo.commit("one");

    let git = Git::around(&repo.dir()).only_git();
    let first = git.discover_repo().unwrap().unwrap();
    let spawns_after_first = git.started();
    assert_eq!(spawns_after_first, 1, "worktree discovery is one rev-parse");
    let second = git.discover_repo().unwrap().unwrap();
    assert_eq!(first, second);
    assert_eq!(
        git.started(),
        spawns_after_first,
        "cached discovery spawns no git"
    );

    // Same handle derived via `found_at` and `at` reuses the cached location.
    let shared = git.found_at(std::path::Path::new(&first.common));
    let third = shared.at(&repo.dir()).discover_repo().unwrap().unwrap();
    assert_eq!(first, third);
    assert_eq!(git.started(), spawns_after_first);

    // Inside `.git`: `top` is `None`.
    let inside_git = Git::around(&repo.dir().join(".git")).only_git();
    let bare = inside_git.discover_repo().unwrap().unwrap();
    assert_eq!(bare.top, None);

    // Outside any repo: `Ok(None)`.
    let outside = repo.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    assert_eq!(
        Git::around(&outside).only_git().discover_repo().unwrap(),
        None
    );
}

#[test]
fn update_ref_states_reflog_config_writers_and_empty_tree() {
    use aigit_core::RefUpdate;
    let repo = Repo::new("git-write-helpers");
    let one = repo.commit("one");
    let two = repo.commit("two");
    let lib = repo.open(How::Library);

    // Create-if-missing (`old = Some("")`): Moved, then AlreadyThere, then Raced.
    assert_eq!(
        lib.update_ref("refs/aigit/newref", &one, Some(""), None)
            .unwrap(),
        RefUpdate::Moved
    );
    assert_eq!(
        lib.update_ref("refs/aigit/newref", &one, Some(""), None)
            .unwrap(),
        RefUpdate::AlreadyThere
    );
    assert_eq!(
        lib.update_ref("refs/aigit/newref", &two, Some(""), None)
            .unwrap(),
        RefUpdate::Raced {
            now: Some(one.clone())
        }
    );
    assert_eq!(
        lib.ref_commit("refs/aigit/newref").unwrap().as_deref(),
        Some(one.as_str())
    );

    // CAS with reflog message: Moved, AlreadyThere, Raced, and LockBusy.
    assert_eq!(
        lib.update_ref("refs/heads/main", &one, Some(&two), Some("aigit: custom"))
            .unwrap(),
        RefUpdate::Moved
    );
    assert_eq!(
        lib.last_reflog_message("refs/heads/main")
            .unwrap()
            .as_deref(),
        Some("aigit: custom")
    );
    assert_eq!(
        lib.update_ref("refs/heads/main", &one, Some(&two), Some("aigit: again"))
            .unwrap(),
        RefUpdate::AlreadyThere
    );
    assert_eq!(
        lib.update_ref("refs/heads/main", &two, Some(&two), Some("aigit: stale"))
            .unwrap(),
        RefUpdate::Raced {
            now: Some(one.clone())
        }
    );
    let lock = repo.dir().join(".git/refs/heads/main.lock");
    fs::write(&lock, "").unwrap();
    let busy = lib
        .update_ref("refs/heads/main", &two, Some(&one), Some("aigit: locked"))
        .unwrap();
    fs::remove_file(&lock).unwrap();
    assert!(matches!(busy, RefUpdate::LockBusy { .. }), "{busy:?}");

    // Config writers invalidate cached library config snapshot.
    lib.config_set("aigit.testKey", "v1").unwrap();
    assert_eq!(lib.config("aigit.testKey").unwrap().as_deref(), Some("v1"));
    lib.config_local_set("aigit.testKey", "v2").unwrap();
    assert_eq!(lib.config("aigit.testKey").unwrap().as_deref(), Some("v2"));
    lib.config_local_add("aigit.multi", "a").unwrap();
    lib.config_local_add("aigit.multi", "b").unwrap();
    assert_eq!(lib.config_local_all("aigit.multi").unwrap(), ["a", "b"]);
    lib.config_local_unset_all("aigit.multi", Some("^a$"))
        .unwrap();
    assert_eq!(lib.config_local_all("aigit.multi").unwrap(), ["b"]);
    assert!(lib.config_bool("aigit.boolMissing", true));
    lib.config_set("aigit.boolKey", "off").unwrap();
    assert!(!lib.config_bool("aigit.boolKey", true));

    // `empty_tree` matches `git mktree` and caches across calls.
    let e1 = lib.empty_tree().unwrap();
    let after = lib.started();
    let e2 = lib.empty_tree().unwrap();
    assert_eq!(e1, e2);
    assert_eq!(lib.started(), after);
}

#[test]
fn head_position_stays_pinned_to_gitdir_and_reads_packed_refs() {
    let repo = Repo::new("git-head-pinned");
    let one = repo.commit("one");
    let nested = repo.dir().join("sub/nested");
    fs::create_dir_all(nested.parent().unwrap()).unwrap();
    repo.git(&[
        "worktree",
        "add",
        "-b",
        "nested-br",
        nested.to_str().unwrap(),
    ]);
    let wt_gitdir = repo.dir().join(".git/worktrees/nested");
    repo.git(&["pack-refs", "--all", "--prune"]);

    let lib = repo.open(How::Library);
    let prog = repo.open(How::Program);
    let expect = (one.clone(), Some("refs/heads/nested-br".to_string()));
    if !library_is_off() {
        assert_eq!(lib.head_in(&wt_gitdir), Some(expect.clone()));
    }
    assert_eq!(lib.head_position(&wt_gitdir).unwrap(), expect);
    assert_eq!(prog.head_position(&wt_gitdir).unwrap(), expect);

    // Even if `nested/.git` is removed, `head_position` with `only_git()` stays pinned
    // to `wt_gitdir` instead of walking upward into the outer repository.
    fs::remove_file(nested.join(".git")).unwrap();
    assert_eq!(prog.at(&nested).head_position(&wt_gitdir).unwrap(), expect);
    assert_eq!(lib.at(&nested).head_position(&wt_gitdir).unwrap(), expect);
}

// W13: Git 布尔解析在内置库与 git 进程下保持一致（true/yes/on/非零整数、false/no/off/0/空串、
// 无值键为真、大小写不敏感、去掉首尾空白；非法值退回默认），Inside::usual_histories 同样遵循。
#[test]
fn config_bool_and_usual_histories_follow_unified_git_bool_rules() {
    let repo = Repo::new("git-bool-unified");
    let one = repo.commit("one");
    let cfg_path = repo.dir().join(".git/config");
    let mut cfg = fs::read_to_string(&cfg_path).unwrap();
    cfg.push_str(
        "\n[aigit]\n\
         \tboolNoVal\n\
         \tboolEmpty =\n\
         \tboolTwo = 2\n\
         \tboolNeg = -3\n\
         \tboolZero = 0\n\
         \tboolYesMixed = \" YeS \"\n\
         \tboolFalseSpaced = \" false \"\n\
         \tboolOn = ON\n\
         \tboolOff = Off\n\
         \tboolBad = maybe\n",
    );
    fs::write(&cfg_path, cfg).unwrap();

    for how in [How::Library, How::Program] {
        let git = repo.open(how);
        for key in [
            "aigit.boolNoVal",
            "aigit.boolTwo",
            "aigit.boolNeg",
            "aigit.boolYesMixed",
            "aigit.boolOn",
        ] {
            assert!(git.config_bool(key, false), "{how:?} {key} must be true");
        }
        for key in [
            "aigit.boolEmpty",
            "aigit.boolZero",
            "aigit.boolFalseSpaced",
            "aigit.boolOff",
        ] {
            assert!(!git.config_bool(key, true), "{how:?} {key} must be false");
        }
        assert!(git.config_bool("aigit.boolBad", true));
        assert!(!git.config_bool("aigit.boolBad", false));
        assert!(git.config_bool("aigit.boolUnset", true));
        assert!(!git.config_bool("aigit.boolUnset", false));
    }

    if !library_is_off() {
        // core.logAllRefUpdates = 2 is true under git bool rules -> gix handles ref creation.
        repo.git(&["config", "core.logAllRefUpdates", "2"]);
        let lib = repo.open(How::Library);
        let before = lib.started();
        lib.update_ref("refs/aigit/t/b1", &one, None, None).unwrap();
        assert_eq!(lib.started(), before, "logAllRefUpdates=2 is usual");

        // Valueless core.logAllRefUpdates is true -> gix handles ref creation.
        repo.git(&["config", "--unset-all", "core.logAllRefUpdates"]);
        let mut cfg = fs::read_to_string(&cfg_path).unwrap();
        cfg.push_str("\n[core]\n\tlogAllRefUpdates\n");
        fs::write(&cfg_path, cfg).unwrap();
        lib.rest();
        let before = lib.started();
        lib.update_ref("refs/aigit/t/b2", &one, None, None).unwrap();
        assert_eq!(lib.started(), before, "valueless logAllRefUpdates is usual");

        // core.logAllRefUpdates = always is not a bool -> falls back to git.
        repo.git(&["config", "core.logAllRefUpdates", "always"]);
        lib.rest();
        let before = lib.started();
        lib.update_ref("refs/aigit/t/b3", &one, None, None).unwrap();
        assert!(
            lib.started() > before,
            "logAllRefUpdates=always must use git"
        );
    }
}

// W11.6: 核心依据 git 配置 aigit.mainHookChained 决定写 refs/aigit/* 时是否跳过钩子，
// 不再扫描钩子脚本里的 BRANCHES_ONLY 注释；旧安装缺配置时走集中兼容兜底。
#[test]
fn main_hook_chained_config_controls_ref_hook_bypass() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let repo = Repo::new("w11-hook-cfg");
    let one = repo.commit("one");
    let hook = repo.dir().join(".git/hooks/reference-transaction");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();

    // Config explicitly says reference-transaction is NOT chained -> gix bypasses hook without
    // scanning hook body (even though hook has no BRANCHES_ONLY comment).
    repo.git(&["config", "aigit.mainHookChained", "none"]);
    let lib = repo.open(How::Library);
    let before = lib.started();
    lib.update_ref("refs/aigit/t/c1", &one, None, None).unwrap();
    assert_eq!(
        lib.started(),
        before,
        "aigit.mainHookChained=none must bypass hook without reading script body"
    );

    // Config says only post-commit is chained -> reference-transaction still bypassed.
    repo.git(&["config", "aigit.mainHookChained", "post-commit"]);
    lib.rest();
    let before = lib.started();
    lib.update_ref("refs/aigit/t/c2", &one, None, None).unwrap();
    assert_eq!(lib.started(), before);

    // Config says reference-transaction IS chained -> must invoke git.
    repo.git(&[
        "config",
        "aigit.mainHookChained",
        "post-commit,reference-transaction",
    ]);
    lib.rest();
    let before = lib.started();
    lib.update_ref("refs/aigit/t/c3", &one, None, None).unwrap();
    assert!(
        lib.started() > before,
        "chained reference-transaction must invoke git"
    );

    // Legacy fallback: unset config + BRANCHES_ONLY comment still bypasses hook.
    repo.git(&["config", "--unset", "aigit.mainHookChained"]);
    fs::write(
        &hook,
        "#!/bin/sh\n# aigit: only refs/heads/ moves are looked at\nexit 0\n",
    )
    .unwrap();
    lib.rest();
    let before = lib.started();
    lib.update_ref("refs/aigit/t/c4", &one, None, None).unwrap();
    assert_eq!(
        lib.started(),
        before,
        "legacy BRANCHES_ONLY fallback must keep working before init backfill"
    );
}
