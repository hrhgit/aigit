use super::*;
fn remove_loose_object(repo: &Repo, sha: &str) {
    let p = repo
        .dir()
        .join(".git/objects")
        .join(&sha[..2])
        .join(&sha[2..]);
    if p.exists() {
        fs::remove_file(&p).unwrap();
    }
}

#[derive(Clone, Copy)]
enum Case {
    R01MissingBlob,
    R01MissingSubtree,
    T1aMissingFromTreeEmpty,
    T16MissingFromTreeEdit,
    T2aMissingUnchangedBlob,
    T2bMissingUnchangedSubtree,
    T2cMissingNestedBlob,
    T2dCopyMissingFromBlob,
    T3CorruptZlibTail,
}
fn build_case(label: &str, case: Case) -> (Repo, Store, String, String) {
    let repo = Repo::new(label);
    fs::create_dir_all(repo.dir().join("sub")).unwrap();
    fs::write(repo.dir().join("a.txt"), "a\n").unwrap();
    fs::write(repo.dir().join("sub/b.txt"), "b\n").unwrap();
    repo.git(&["add", "."]);
    repo.git(&["commit", "-q", "-m", "c0"]);
    let c0 = repo.git(&["rev-parse", "HEAD"]);
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();

    let tip = match case {
        Case::R01MissingBlob => {
            let c1 = commit_file(&repo, &c0, "bad.txt", "secret-blob-payload\n", "c1");
            let c2 = commit_file(&repo, &c1, "toggle.txt", "2\n", "c2");
            let t1 = repo.git(&["rev-parse", &format!("{c1}^{{tree}}")]);
            let c3 = commit_tree_parents(&repo, &t1, &[&c2], "c3");
            let blob = repo.git(&["rev-parse", &format!("{c1}:bad.txt")]);
            remove_loose_object(&repo, &blob);
            c3
        }
        Case::R01MissingSubtree => {
            let c1 = commit_file(&repo, &c0, "badsub/x.txt", "sub-payload\n", "c1");
            let c2 = commit_file(&repo, &c1, "toggle.txt", "2\n", "c2");
            let t1 = repo.git(&["rev-parse", &format!("{c1}^{{tree}}")]);
            let c3 = commit_tree_parents(&repo, &t1, &[&c2], "c3");
            let sub = repo.git(&["rev-parse", &format!("{c1}:badsub")]);
            remove_loose_object(&repo, &sub);
            c3
        }
        Case::T1aMissingFromTreeEmpty => {
            let t0 = repo.git(&["rev-parse", &format!("{c0}^{{tree}}")]);
            let c1 = commit_tree_parents(&repo, &t0, &[&c0], "empty");
            remove_loose_object(&repo, &t0);
            c1
        }
        Case::T16MissingFromTreeEdit => {
            let t0 = repo.git(&["rev-parse", &format!("{c0}^{{tree}}")]);
            let c1 = commit_file(&repo, &c0, "a.txt", "a2\n", "edit");
            remove_loose_object(&repo, &t0);
            c1
        }
        Case::T2aMissingUnchangedBlob => {
            let b_a = repo.git(&["rev-parse", &format!("{c0}:a.txt")]);
            let c1 = commit_file(&repo, &c0, "x.txt", "x\n", "add x");
            remove_loose_object(&repo, &b_a);
            c1
        }
        Case::T2bMissingUnchangedSubtree => {
            let s_sub = repo.git(&["rev-parse", &format!("{c0}:sub")]);
            let c1 = commit_file(&repo, &c0, "x.txt", "x\n", "add x");
            remove_loose_object(&repo, &s_sub);
            c1
        }
        Case::T2cMissingNestedBlob => {
            let blob = repo.git(&["rev-parse", &format!("{c0}:sub/b.txt")]);
            let tip = commit_file(&repo, &c0, "other", "x", "unrelated edit");
            remove_loose_object(&repo, &blob);
            tip
        }
        Case::T2dCopyMissingFromBlob => {
            let b_a = repo.git(&["rev-parse", &format!("{c0}:a.txt")]);
            let c1 = commit_file(&repo, &c0, "copy.txt", "a\n", "copy a");
            remove_loose_object(&repo, &b_a);
            c1
        }
        Case::T3CorruptZlibTail => {
            let payload = "0123456789abcdef".repeat(4096);
            let c1 = commit_file(&repo, &c0, "big.bin", &payload, "big");
            let blob = repo.git(&["rev-parse", &format!("{c1}:big.bin")]);
            let p = repo
                .dir()
                .join(".git/objects")
                .join(&blob[..2])
                .join(&blob[2..]);
            let mut bytes = fs::read(&p).unwrap();
            fs::remove_file(&p).unwrap();
            let len = bytes.len();
            for b in &mut bytes[len - 20..] {
                *b ^= 0xff;
            }
            fs::write(&p, bytes).unwrap();
            c1
        }
    };
    (repo, store, c0, tip)
}

#[test]
fn r01_and_r33_shared_advance_integrity_parity_between_gix_and_nolib() {
    let cases = [
        ("r01_missing_blob", Case::R01MissingBlob, false),
        ("r01_missing_subtree", Case::R01MissingSubtree, false),
        (
            "t1a_missing_from_tree_empty",
            Case::T1aMissingFromTreeEmpty,
            true,
        ),
        (
            "t16_missing_from_tree_edit",
            Case::T16MissingFromTreeEdit,
            true,
        ),
        (
            "t2a_missing_unchanged_blob",
            Case::T2aMissingUnchangedBlob,
            true,
        ),
        (
            "t2b_missing_unchanged_subtree",
            Case::T2bMissingUnchangedSubtree,
            true,
        ),
        (
            "t2c_missing_unchanged_nested_blob",
            Case::T2cMissingNestedBlob,
            true,
        ),
        (
            "t2d_copy_missing_from_blob",
            Case::T2dCopyMissingFromBlob,
            true,
        ),
        ("t3_corrupt_zlib_tail", Case::T3CorruptZlibTail, true),
    ];

    for (name, case, expect_ok) in cases {
        let (r_lib, s_lib, c0_lib, tip_lib) = build_case(&format!("{name}-lib"), case);
        let (r_git, _s_git_init, c0_git, tip_git) = build_case(&format!("{name}-git"), case);
        let s_git =
            Store::open_with(aigit_core::Git::new(r_git.dir().join(".git")).only_git()).unwrap();

        let res_lib = request::handle(
            &s_lib,
            &json!({"protocol": 2, "op": "advance", "commit": tip_lib, "shared": true}),
        );
        let res_git = request::handle(
            &s_git,
            &json!({"protocol": 2, "op": "advance", "commit": tip_git, "shared": true}),
        );
        assert_eq!(
            res_lib.is_ok(),
            res_git.is_ok(),
            "{name}: gix={res_lib:?} vs nolib={res_git:?}"
        );
        assert_eq!(
            res_lib.is_ok(),
            expect_ok,
            "{name}: expected ok={expect_ok}, got gix={res_lib:?} nolib={res_git:?}"
        );
        if !expect_ok {
            assert_eq!(
                s_lib.git.ref_commit(MAIN).unwrap().as_deref(),
                Some(c0_lib.as_str())
            );
            assert_eq!(
                s_git.git.ref_commit(MAIN).unwrap().as_deref(),
                Some(c0_git.as_str())
            );
        }
        drop(r_lib);
        drop(r_git);
    }
}

#[test]
fn r24_online_partial_clone_refuses_missing_objects_without_lazy_fetch() {
    let origin = Repo::new("r24-origin");
    let bare = origin.root.join("origin.git");
    let run_git = |cwd: &Path, args: &[&str]| {
        let out = Command::new("git")
            .current_dir(cwd)
            .env("HOME", &origin.root)
            .env("GIT_CONFIG_GLOBAL", origin.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run_git(
        &origin.root,
        &["init", "--bare", "-q", bare.to_str().unwrap()],
    );
    run_git(&bare, &["config", "uploadpack.allowfilter", "true"]);
    let work = origin.root.join("work");
    run_git(
        &origin.root,
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    fs::write(work.join("a.txt"), "base\n").unwrap();
    run_git(&work, &["add", "a.txt"]);
    run_git(&work, &["commit", "-q", "-m", "c0"]);
    let c0 = run_git(&work, &["rev-parse", "HEAD"]);
    fs::write(work.join("b.txt"), "second\n").unwrap();
    run_git(&work, &["add", "b.txt"]);
    run_git(&work, &["commit", "-q", "-m", "c1"]);
    let c1 = run_git(&work, &["rev-parse", "HEAD"]);
    let blob_b = run_git(&work, &["rev-parse", &format!("{c1}:b.txt")]);
    run_git(&work, &["push", "-q", "origin", "HEAD:refs/heads/main"]);

    for filter in ["blob:none", "tree:0"] {
        let partial = origin
            .root
            .join(format!("partial-{}", filter.replace(':', "-")));
        let url = format!("file://{}", bare.display());
        run_git(
            &origin.root,
            &[
                "clone",
                "-q",
                "--bare",
                &format!("--filter={filter}"),
                &url,
                partial.to_str().unwrap(),
            ],
        );
        run_git(&partial, &["update-ref", "refs/heads/main", &c0]);
        let store = Store::init(&partial, &partial, Some("main")).unwrap();
        let err = req_err(
            &store,
            json!({"op": "advance", "commit": c1, "shared": true}),
        );
        assert_eq!(err.code, "git", "{filter}: {err:?}");
        assert_eq!(
            store.git.ref_commit(MAIN).unwrap().as_deref(),
            Some(c0.as_str())
        );
        // Confirm blob_b was NOT lazily fetched into the partial clone!
        let check = Command::new("git")
            .current_dir(&partial)
            .env("GIT_NO_LAZY_FETCH", "1")
            .args(["cat-file", "-e", &blob_b])
            .status()
            .unwrap();
        assert!(
            !check.success(),
            "R-24 {filter}: lazy fetch pulled missing blob {blob_b}!"
        );
    }
}
