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
