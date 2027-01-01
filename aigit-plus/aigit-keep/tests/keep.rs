use aigit_test_kit::TestRepo;
use std::fs;

fn project(name: &str) -> TestRepo {
    let bin = aigit_test_kit::cargo_bin!("aigit-keep");
    let mut repo = TestRepo::new("aigit-keep", name, bin);
    repo.link_bin(bin, "aigit-keep");
    repo.set_env("AIGIT_NO_RUNNER", "1");
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "initial"]);
    repo
}

#[test]
fn ignored_before_first_snapshot_and_saved_only_on_change() {
    let r = project("local");
    r.init_aigit();
    let dir = r.connect("writer");
    r.aigit(&dir, &["keep", "add", "/notes/"]);
    r.write(&dir, "notes/item", "first");
    r.write(&dir, "src/file", "one");
    for (i, paths) in [
        vec![],
        vec!["--path", "notes/item", "--path", "src/file"],
        vec!["--path", "src"],
    ]
    .into_iter()
    .enumerate()
    {
        r.write(&dir, "src/file", &i.to_string());
        let mut args = vec!["publish"];
        args.extend(paths);
        let out = r.aigit(&dir, &args);
        let commit = out["published"].as_str().unwrap();
        assert_eq!(
            r.git(&dir, &["ls-tree", "-r", "--name-only", commit]),
            "src/file"
        );
    }
    let scoped = r.aigit_raw(&dir, &["publish", "--path", "notes"], &[], None);
    assert_ne!(scoped.code, 0, "ignored directory must not be published");
    r.git(&dir, &["add", "-A"]);
    r.git(&dir, &["commit", "-qm", "regular"]);
    assert!(r.git(&dir, &["ls-tree", "HEAD", "notes"]).is_empty());
    let end = || {
        let input =
            serde_json::json!({"protocol":1, "agent":"demo", "session":"one", "dir":dir, "at":1});
        let out = r.aigit_raw(
            &dir,
            &["keep", "agent-turn-end"],
            &[],
            Some(input.to_string().as_bytes()),
        );
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    };
    end();
    end();
    let history = || {
        r.aigit(&dir, &["keep", "log", "/notes/"])["versions"]
            .as_array()
            .unwrap()
            .clone()
    };
    let first = history();
    assert_eq!(first.len(), 1);
    r.write(&dir, "notes/item", "second");
    end();
    assert_eq!(history().len(), 2);
    r.aigit(
        &dir,
        &["keep", "restore", "/notes/", first[0].as_str().unwrap()],
    );
    assert_eq!(r.read(&dir, "notes/item"), "first");
    assert_eq!(history().len(), 3);
    assert!(r.git(&dir, &["ls-files", "notes"]).is_empty());
}

#[test]
fn tracked_and_old_paths_refused_and_push_checks_all_commits() {
    let r = project("push");
    let dir = &r.repo;
    let bare = r.root.join("push.git");
    let remote = bare.to_str().unwrap();
    r.git(dir, &["init", "--bare", "-q", remote]);
    r.write_exec(
        dir.join(".git/hooks/pre-push"),
        "#!/bin/sh\ncat > .git/received\n",
    );
    r.write(dir, "old/item", "old");
    r.git(dir, &["add", "old"]);
    let add = |name: &str| r.aigit_raw(dir, &["keep", "add", name], &[], None);
    assert_eq!(add("/old/").json["error"], "tracked");
    r.git(dir, &["commit", "-qm", "old"]);
    r.git(dir, &["rm", "-qr", "old"]);
    r.git(dir, &["commit", "-qm", "removed"]);
    assert_eq!(add("/old/").json["error"], "history");
    assert_eq!(add("/notes/").code, 0);
    r.git(dir, &["push", remote, "main"]);
    assert!(r.read(dir, ".git/received").contains("refs/heads/main"));
    let old = r.git(&bare, &["rev-parse", "refs/heads/main"]);
    r.write(dir, "notes/item", "sample");
    r.git(dir, &["add", "-f", "notes/item"]);
    r.git(dir, &["commit", "-qm", "forced"]);
    r.git(dir, &["rm", "-qr", "notes"]);
    r.git(dir, &["commit", "-qm", "removed"]);
    assert_ne!(r.git_try(dir, &["push", remote, "main"]).code, 0);
    assert_eq!(r.git(&bare, &["rev-parse", "refs/heads/main"]), old);
    assert!(fs::metadata(dir.join(".git/hooks/pre-push")).is_ok());
}

#[test]
fn opt_in_sync_and_conflict_keep_both_versions() {
    let a = project("sync-a");
    let b = project("sync-b");
    let remote = a.root.join("private.git");
    let url = remote.to_str().unwrap();
    a.git(&a.repo, &["init", "--bare", "-q", "-b", "main", url]);
    a.aigit(&a.repo, &["keep", "add", "/local/"]);
    a.write(&a.repo, "local/only", "local");
    a.aigit(&a.repo, &["keep", "save"]);
    assert!(a.git(&remote, &["for-each-ref"]).is_empty());
    for r in [&a, &b] {
        r.aigit(&r.repo, &["keep", "add", "/notes/", "--sync", url]);
    }
    a.write(&a.repo, "notes/item", "base");
    a.aigit(&a.repo, &["keep", "save"]);
    b.aigit(&b.repo, &["keep", "save"]);
    assert_eq!(b.read(&b.repo, "notes/item"), "base");
    assert!(!b.repo.join("local").exists());
    a.write(&a.repo, "notes/left", "one");
    b.write(&b.repo, "notes/right", "two");
    a.aigit(&a.repo, &["keep", "save"]);
    b.aigit(&b.repo, &["keep", "save"]);
    a.aigit(&a.repo, &["keep", "save"]);
    assert_eq!(a.read(&a.repo, "notes/right"), "two");
    assert_eq!(b.read(&b.repo, "notes/left"), "one");
    a.write(&a.repo, "notes/item", "a");
    b.write(&b.repo, "notes/item", "b");
    a.aigit(&a.repo, &["keep", "save"]);
    let result = b.aigit(&b.repo, &["keep", "save"]);
    let conflict = &result["conflicts"][0];
    assert_eq!(conflict["dir"], "/notes/");
    assert_eq!(b.read(&b.repo, "notes/item"), "b");
    assert_eq!(a.git(&remote, &["show", "main:item"]), "a");
    let status = b.aigit(&b.repo, &["keep", "status"]);
    assert_eq!(status["conflicts"], result["conflicts"]);
    let private = status["histories"].as_array().unwrap()[0]["store"]
        .as_str()
        .unwrap();
    let local = conflict["local"].as_str().unwrap();
    let other = conflict["remote"].as_str().unwrap();
    for (id, expected) in [(local, "b"), (other, "a")] {
        assert_eq!(
            b.git(
                std::path::Path::new(private),
                &["show", &format!("{id}:item")]
            ),
            expected
        );
    }
    b.aigit(&b.repo, &["keep", "resolve", "/notes/", other]);
    a.aigit(&a.repo, &["keep", "save"]);
    assert_eq!(a.read(&a.repo, "notes/item"), "b");
    assert_eq!(
        b.aigit(&b.repo, &["keep", "status"])["conflicts"],
        serde_json::json!([])
    );
    assert!(a.git(&a.repo, &["ls-files", "notes", "local"]).is_empty());
    assert!(a.git(&a.repo, &["for-each-ref", "refs/remotes"]).is_empty());
}

#[test]
fn cannot_use_project_or_public_remote() {
    let r = project("wrong-remote");
    let bare = r.root.join("project.git");
    let url = bare.to_str().unwrap();
    r.git(&r.repo, &["init", "--bare", "-q", url]);
    r.git(&r.repo, &["remote", "add", "origin", url]);
    for target in [
        url,
        "git@github.com:demo/project.git",
        "https://example.invalid/public.git",
    ] {
        let out = r.aigit_raw(
            &r.repo,
            &["keep", "add", "/notes/", "--sync", target],
            &[],
            None,
        );
        assert_ne!(out.code, 0, "{target}");
    }
    assert!(r.git(&bare, &["for-each-ref"]).is_empty());
    assert!(
        r.git(&r.repo, &["config", "--local", "--list"])
            .lines()
            .all(|line| !line.starts_with("aigit-keep.dir="))
    );
}
