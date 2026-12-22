//! Unified worktree location (`worktree::locate`), root derivation (bare repo
//! `git_dir="."` and relative `<gitdir>/gitdir`), strict `.git` back-pointer
//! validation, non-escaping git commands (including `AIGIT_NO_LIB=1`),
//! `Unreachable` vs `Gone`, `has_markers` EACCES safety, and unified 7-item
//! `git_busy` / `branch_in_use` (W02).
mod common;

use common::{Lab, landed};
#[cfg(unix)]
use serde_json::json;
use std::fs;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

// W02 #1: relative `<gitdir>/gitdir` (git 2.48+ `worktree.useRelativePaths`) and
// bare-repo center `git_dir == "."` both resolve cleanly across `dirs`, `show`,
// `close_gone`, and `spread`.
#[test]
fn relative_gitdir_and_bare_repo_resolve_worktree_roots_consistently() {
    let lab = Lab::new("wl-rel-gitdir");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // Convert `.git/worktrees/w1/gitdir` to a relative path pointing to `w1/.git`.
    let w1_gd = repo.join(".git/worktrees/w1");
    let w1_dotgit = w1.join(".git");
    // Depth from `repo/.git/worktrees/w1` to `lab.root/w1/.git` is `../../../../w1/.git`.
    assert_eq!(
        w1_gd
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap(),
        lab.root
    );
    fs::write(w1_gd.join("gitdir"), "../../../../w1/.git\n").unwrap();
    assert!(w1_dotgit.is_file());

    lab.set_line(&w1, "f.txt", 2, "rel-one");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);

    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown["change"]["state"], "open", "{shown}");
    assert_eq!(
        shown["dir"]["gone"], false,
        "relative gitdir must resolve live: {shown}"
    );

    // `spread` still reaches `w1` cleanly through the relative gitdir.
    lab.write(&w2, "from_w2.txt", "hi\n");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.wait_followed(&w1, &lab.main());
    assert_eq!(lab.git(&w1, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.read(&w1, "from_w2.txt"), "hi\n");

    // Bare repository center: `aigit init` + linked worktree `b1` works cleanly,
    // and `show.dir.gone` agrees with `close_gone`.
    let bare = lab.root.join("bare.git");
    lab.git(
        &repo,
        &["clone", "-q", "--bare", ".", bare.to_str().unwrap()],
    );
    lab.quiet(&bare, &["init"]);
    lab.quiet(&bare, &["queue", "run"]);
    let b1 = lab.root.join("b1");
    lab.quiet(&bare, &["connect", b1.to_str().unwrap()]);
    lab.set_line(&b1, "f.txt", 2, "bare-edit");
    let pub_r = lab.run(&b1, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(pub_r.code, 0, "{} {}", pub_r.out, pub_r.err);
    let bc = pub_r.json["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let show_b = lab.run(&bare, &["show", &bc], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(show_b.json["dir"]["gone"], false, "{}", show_b.out);
    let dirs_b = lab.run(&bare, &["dirs"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(dirs_b.code, 0, "{} {}", dirs_b.out, dirs_b.err);
    assert!(
        dirs_b.json["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["change"] == bc.as_str()),
        "{}",
        dirs_b.out
    );
}

// W02 #2: nested worktree inside `repo` whose `.git` disappeared or was replaced
// with a bogus empty `.git/` directory NEVER escapes into parent repo under either
// gix or `AIGIT_NO_LIB=1`.
#[test]
fn nested_missing_or_bogus_dotgit_never_escapes_to_parent_repo() {
    for no_lib in [false, true] {
        let lab = Lab::new(&format!("wl-no-escape-{no_lib}"));
        let repo = lab.repo();
        // Give parent `repo` an open change before adding the nested worktree (or ignore `sub/`).
        lab.write(&repo, ".gitignore", "sub/\n");
        lab.git(&repo, &["add", ".gitignore"]);
        lab.git(&repo, &["commit", "-q", "-m", "ignore sub"]);
        lab.set_line(&repo, "f.txt", 2, "parent-edit");
        lab.quiet(&repo, &["publish"]);
        let parent_change = lab.change(&repo);

        let nested = repo.join("sub/nested_wt");
        fs::create_dir_all(nested.parent().unwrap()).unwrap();
        let conn = lab.run(
            &repo,
            &["connect", nested.to_str().unwrap()],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        assert_eq!(conn.code, 0, "{} {}", conn.out, conn.err);

        // Case A: delete `nested/.git` (simulating missing/unmounted nested worktree).
        fs::remove_file(nested.join(".git")).unwrap();
        let mut envs = vec![("AIGIT_NO_RUNNER", "1")];
        if no_lib {
            envs.push(("AIGIT_NO_LIB", "1"));
        }
        let dirs = lab.run(&repo, &["dirs"], &envs, None);
        assert_eq!(dirs.code, 0, "{} {}", dirs.out, dirs.err);
        let listed = dirs.json["dirs"].as_array().unwrap();
        let nested_canonical = nested.canonicalize().unwrap();
        assert!(
            !listed.iter().any(|d| {
                d["dir"]
                    .as_str()
                    .and_then(|path| Path::new(path).canonicalize().ok())
                    .is_some_and(|path| path == nested_canonical)
                    && d["change"] == parent_change.as_str()
            }),
            "nested worktree with missing .git must never report parent repo's change (no_lib={no_lib}): {}",
            dirs.out
        );

        // Case B: place an empty bogus `.git/` directory in `nested`: `locate` checks the
        // `.git` back-pointer and rejects it as not belonging to `nested`'s gitdir.
        fs::create_dir(nested.join(".git")).unwrap();
        let dirs2 = lab.run(&repo, &["dirs"], &envs, None);
        assert_eq!(dirs2.code, 0, "{} {}", dirs2.out, dirs2.err);
        assert!(
            !dirs2.json["dirs"].as_array().unwrap().iter().any(|d| {
                d["dir"]
                    .as_str()
                    .and_then(|path| Path::new(path).canonicalize().ok())
                    .is_some_and(|path| path == nested_canonical)
            }),
            "bogus empty .git/ dir must not pass locate back-pointer check: {}",
            dirs2.out
        );
    }
}

// W02 #3 & #4: `chmod 000` unreadable worktree root -> `Unreachable` (never closes
// open change, never clears `unresolved`, warns & skips); `chmod 000` on a file with
// conflict markers keeps `unresolved` intact so `land` refuses instead of landing markers.
#[cfg(unix)]
#[test]
fn unreadable_worktree_and_conflict_file_stay_safe_without_closing_or_clearing() {
    use std::os::unix::fs::PermissionsExt;
    struct RestorePerm(PathBuf, u32);
    impl Drop for RestorePerm {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(self.1));
        }
    }

    // Skip if running as root (UID 0 ignores chmod 000 EACCES).
    if unsafe { libc_geteuid() } == 0 {
        return;
    }

    // (a) Unreadable worktree root (`chmod 000`) -> `Unreachable`: change stays open.
    let lab = Lab::new("wl-unreach-root");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    lab.set_line(&w1, "f.txt", 2, "one");
    lab.ok(&w1, &["publish"]);
    let c1 = lab.change(&w1);
    let _guard = RestorePerm(w1.clone(), 0o755);
    fs::set_permissions(&w1, fs::Permissions::from_mode(0o000)).unwrap();

    let ls = lab.run(&w2, &["ls"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(ls.code, 0, "{} {}", ls.out, ls.err);
    let shown = lab.ok(&repo, &["show", &c1]);
    assert_eq!(
        shown["change"]["state"], "open",
        "EACCES worktree is Unreachable, must NEVER close change: {shown}"
    );
    assert_eq!(shown["dir"]["gone"], false, "{shown}");
    drop(_guard);

    // (b) Unreadable conflict-marker file (`chmod 000` on `f.txt`): `status` keeps `unresolved`.
    let lab2 = Lab::new("wl-eacces-markers");
    let (a, b) = (lab2.connect("a"), lab2.connect("b"));
    lab2.set_line(&a, "f.txt", 5, "a-five");
    lab2.set_line(&b, "f.txt", 5, "b-five");
    assert!(landed(&lab2.ok(&a, &["land"])));
    lab2.settle();
    let m = lab2.ok(&b, &["merge"]);
    assert_eq!(m["unresolved"], json!(["f.txt"]), "{m}");
    assert!(lab2.read(&b, "f.txt").contains("<<<<<<<"));

    let fpath = b.join("f.txt");
    let _fguard = RestorePerm(fpath.clone(), 0o644);
    fs::set_permissions(&fpath, fs::Permissions::from_mode(0o000)).unwrap();

    let st = lab2.ok(&b, &["status"]);
    assert_eq!(
        st["unresolved"],
        json!(["f.txt"]),
        "EACCES reading f.txt must NOT clear unresolved: {st}"
    );
    drop(_fguard);

    // After restoring permissions, `land` still refuses because conflict markers remain.
    let land_r = lab2.run(&b, &["land"], &[], None);
    assert_ne!(
        land_r.code, 0,
        "must refuse to land conflict markers: {}",
        land_r.out
    );
}

#[cfg(unix)]
unsafe fn libc_geteuid() -> u32 {
    // Check `id -u` without pulling in `libc` (keeping platform boundary clean).
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(1000)
}

// W02 #5: unified 7-item `git_busy`/`branch_in_use` list — `BISECT_START` (without
// `BISECT_LOG`) and `MERGE_HEAD`/`CHERRY_PICK_HEAD`/`REVERT_HEAD`/`sequencer` block
// BOTH workdir commands (`sync`/`publish`) AND `mirror::align` branch advancement.
#[test]
fn unified_git_busy_markers_block_both_workdir_commands_and_mirror_align() {
    let cases: &[(&str, &str, bool)] = &[
        ("BISECT_START", "bisect", false),
        ("MERGE_HEAD", "merge", false),
        ("CHERRY_PICK_HEAD", "cherry-pick", false),
        ("REVERT_HEAD", "revert", false),
        ("sequencer", "sequencer", true),
    ];
    for &(marker, expect_word, is_dir) in cases {
        let lab = Lab::new(&format!("wl-busy-{}", marker.to_lowercase()));
        let repo = lab.repo();
        let w1 = lab.connect("w1");
        let start = lab.main();

        let p = repo.join(".git").join(marker);
        if is_dir {
            fs::create_dir_all(&p).unwrap();
        } else {
            fs::write(&p, format!("{start}\n")).unwrap();
        }

        // Workdir command (`sync`) refuses with `git_busy`.
        let sync_r = lab.run(&repo, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
        assert_ne!(sync_r.code, 0, "{marker}: sync must refuse: {}", sync_r.out);
        assert_eq!(sync_r.json["error"], "git_busy", "{marker}: {}", sync_r.out);
        assert!(
            sync_r.json["message"]
                .as_str()
                .unwrap_or("")
                .contains(expect_word),
            "{marker}: {}",
            sync_r.out
        );

        // `mirror::align` refuses to advance `refs/heads/main` (even when `main` is detached/elsewhere!).
        lab.set_line(&w1, "f.txt", 2, "two");
        assert!(landed(&lab.ok(&w1, &["land"])));
        lab.settle();
        assert_eq!(
            lab.branch_main(),
            start,
            "{marker}: mirror::align must not advance main while git op is in progress"
        );
        let st = lab.ok(&w1, &["status"]);
        assert_eq!(st["mirror"]["state"], "blocked", "{marker}: {st}");
        assert_eq!(st["mirror"]["alarm"], true, "{marker}: {st}");

        if is_dir {
            fs::remove_dir_all(&p).unwrap();
        } else {
            fs::remove_file(&p).unwrap();
        }
        lab.settle();
        assert_eq!(
            lab.branch_main(),
            lab.main(),
            "{marker}: advances once cleared"
        );
    }
}

// A.1-5: `core.worktree` points the main checkout to a separate directory;
// `dirs`, `mirror::align`, and `close_gone` / `show.dir.gone` all resolve it.
#[test]
fn core_worktree_resolves_across_dirs_align_and_close_gone() {
    let lab = Lab::new("wl-core-worktree");
    let wt_dir = lab.root.join("sep-wt");
    let git_dir = lab.root.join("sep-git");
    fs::create_dir_all(&wt_dir).unwrap();
    lab.git(
        &wt_dir,
        &[
            "init",
            "-q",
            "-b",
            "main",
            "--separate-git-dir",
            git_dir.to_str().unwrap(),
        ],
    );
    lab.git(&wt_dir, &["config", "user.name", "tester"]);
    lab.git(&wt_dir, &["config", "user.email", "tester@example.invalid"]);
    lab.git(
        &wt_dir,
        &["config", "core.worktree", wt_dir.to_str().unwrap()],
    );
    lab.write(&wt_dir, "f.txt", "one\ntwo\n");
    lab.git(&wt_dir, &["add", "f.txt"]);
    lab.git(&wt_dir, &["commit", "-q", "-m", "initial"]);

    lab.quiet(&wt_dir, &["init"]);
    lab.quiet(&wt_dir, &["queue", "run"]);
    lab.quiet(&wt_dir, &["connect", wt_dir.to_str().unwrap()]);

    // Enlist a linked worktree and land a change.
    let w1 = lab.root.join("sep-w1");
    lab.quiet(&wt_dir, &["connect", w1.to_str().unwrap()]);

    lab.write(&wt_dir, "local.txt", "mine\n");
    let pub_r = lab.run(&wt_dir, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(pub_r.code, 0, "{} {}", pub_r.out, pub_r.err);
    let c_main = pub_r.json["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // `dirs` and `show.dir.gone` both see the `core.worktree` checkout as live.
    let dirs = lab.run(&wt_dir, &["dirs"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(dirs.code, 0, "{} {}", dirs.out, dirs.err);
    assert!(
        dirs.json["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["change"] == c_main.as_str()),
        "dirs should list core.worktree checkout: {}",
        dirs.out
    );
    let shown = lab.run(
        &wt_dir,
        &["show", &c_main],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(shown.json["change"]["state"], "open", "{}", shown.out);
    assert_eq!(shown.json["dir"]["gone"], false, "{}", shown.out);

    // Landing from `w1` advances `main` and updates `core.worktree` via `mirror::align`.
    lab.write(&w1, "from_w1.txt", "hello\n");
    let land_r = lab.run(&w1, &["land"], &[], None);
    assert_eq!(land_r.code, 0, "{} {}", land_r.out, land_r.err);
    lab.settle_at(&wt_dir, &git_dir.join("aigit"));
    let st = lab.run(&wt_dir, &["status"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(st.code, 0, "{} {}", st.out, st.err);
    let main_sha = lab.git(&wt_dir, &["rev-parse", "refs/aigit/main"]);
    assert_eq!(
        lab.git(&wt_dir, &["rev-parse", "refs/heads/main"]),
        main_sha
    );
    assert_eq!(lab.read(&wt_dir, "from_w1.txt"), "hello\n");
}

// A.1-5: a linked worktree under `.git/worktrees/` whose directory name is not
// valid UTF-8 must NOT be silently dropped by `checked_out` / `list`:
// `mirror::align` must see it as `Unreachable` and refuse to move `refs/heads/main`
// out from under it.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn non_utf8_worktree_name_is_seen_by_checked_out_and_not_moved_under() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let lab = Lab::new("wl-nonutf8-wt");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let start = lab.main();

    // Detach main checkout so `refs/heads/main` is only checked out in the
    // non-UTF-8 linked worktree.
    lab.git(&repo, &["checkout", "-q", "--detach", &start]);

    let bad_name = OsString::from_vec(b"wt-\xff-main".to_vec());
    let bad_wt_root = lab.root.join(&bad_name);
    let bad_gitdir = repo.join(".git").join("worktrees").join(&bad_name);
    fs::create_dir_all(&bad_wt_root).unwrap();
    fs::create_dir_all(&bad_gitdir).unwrap();
    fs::write(bad_gitdir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(bad_gitdir.join("commondir"), "../..\n").unwrap();
    let mut dotgit_bytes = b"gitdir: ".to_vec();
    dotgit_bytes.extend_from_slice(std::os::unix::ffi::OsStrExt::as_bytes(
        bad_gitdir.as_os_str(),
    ));
    dotgit_bytes.push(b'\n');
    fs::write(bad_wt_root.join(".git"), dotgit_bytes).unwrap();
    let mut gitdir_ptr =
        std::os::unix::ffi::OsStrExt::as_bytes(bad_wt_root.join(".git").as_os_str()).to_vec();
    gitdir_ptr.push(b'\n');
    fs::write(bad_gitdir.join("gitdir"), gitdir_ptr).unwrap();

    // Land a commit from w1 and run status: `mirror::align` must see the
    // non-UTF-8 worktree as `Unreachable` and leave `refs/heads/main` at `start`.
    lab.set_line(&w1, "f.txt", 2, "from-w1");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let st = lab.run(&w1, &["status"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(st.code, 0, "{} {}", st.out, st.err);
    assert_eq!(
        lab.branch_main(),
        start,
        "mirror::align must NOT move refs/heads/main out from under a non-UTF-8 worktree! stderr={}",
        st.err
    );
    assert!(
        st.err.contains("无法访问的工作目录") || st.err.contains("UTF-8"),
        "expected unreachable warning on stderr, got: {}",
        st.err
    );
}
