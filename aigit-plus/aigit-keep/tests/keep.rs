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

fn turn_end(r: &TestRepo, dir: &std::path::Path) -> serde_json::Value {
    serde_json::json!({"v":1, "type":"turn.end", "id":"end", "seq":1, "session":"demo/one",
        "actor":null,"dir":dir, "repo":r.repo.join(".git"), "at":1, "data":null})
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
        let input = turn_end(&r, &dir);
        let out = r.exec(
            "aigit-keep",
            &dir,
            &["agent-event"],
            &[],
            Some(input.to_string().as_bytes()),
        );
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
        assert!(out.out.trim().is_empty(), "{}", out.out);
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

#[test]
fn save_reports_each_failure_after_saving_and_syncing_the_rest() {
    let r = project("partial-save");
    let dir = &r.repo;
    let one = r.root.join("one.git");
    let two = r.root.join("two.git");
    r.aigit(dir, &["keep", "add", "/three/"]);
    for (name, remote) in [("/one/", &one), ("/two/", &two)] {
        let url = remote.to_str().unwrap();
        r.git(dir, &["init", "--bare", "-q", "-b", "main", url]);
        r.aigit(dir, &["keep", "add", name, "--sync", url]);
    }
    fs::rename(&one, r.root.join("offline.git")).unwrap();
    r.write(dir, ".aigit/files/private", "*.key\n");
    r.write(dir, "one/item", "one");
    r.write(dir, "two/item", "two");
    r.write(dir, "three/item.key", "private");
    let out = r.aigit_raw(dir, &["keep", "save"], &[], None);
    assert_ne!(out.code, 0);
    assert_eq!(r.git(&two, &["show", "main:item"]), "two");
    assert_eq!(out.json["ok"], false);
    assert_eq!(out.json["saved"], 2);
    assert_eq!(out.json["conflicts"], serde_json::json!([]));
    assert_eq!(out.json["errors"][0]["dir"], "/three/");
    assert_eq!(out.json["errors"][0]["error"], "private");
    assert_eq!(out.json["errors"][1]["dir"], "/one/");
    assert_eq!(out.json["errors"][1]["error"], "offline");
    fs::rename(r.root.join("offline.git"), &one).unwrap();
    r.write(dir, "two/item", "next");
    let out = r.aigit_raw(dir, &["keep", "save"], &[], None);
    assert_ne!(out.code, 0);
    assert_eq!(out.json["saved"], 1);
    assert_eq!(out.json["errors"].as_array().unwrap().len(), 1);
    assert_eq!(r.git(&one, &["show", "main:item"]), "one");
    assert_eq!(r.git(&two, &["show", "main:item"]), "next");
}

#[cfg(unix)]
#[test]
fn direct_path_invocation_keeps_the_upgrade_link_in_pre_push() {
    let r = project("path-hook");
    let dir = &r.repo;
    let link = r.bin_dir.join("aigit-keep");
    let old = r.root.join("v1");
    let next = r.root.join("v2");
    fs::rename(&link, &old).unwrap();
    std::os::unix::fs::symlink(&old, &link).unwrap();
    let out = r.exec("aigit-keep", dir, &["add", "/one/"], &[], None);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    let hook = r.read(dir, ".git/hooks/pre-push");
    assert!(hook.contains(link.to_str().unwrap()), "{hook}");
    fs::rename(&old, &next).unwrap();
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&next, &link).unwrap();
    let remote = r.root.join("push.git");
    let url = remote.to_str().unwrap();
    r.git(dir, &["init", "--bare", "-q", url]);
    r.git(dir, &["push", url, "main"]);
    let head = r.git(&remote, &["rev-parse", "refs/heads/main"]);
    r.write(dir, "one/item", "sample");
    r.git(dir, &["add", "-f", "one/item"]);
    r.git(dir, &["commit", "-qm", "forced"]);
    let refused = r.git_try(dir, &["push", url, "main"]);
    assert_ne!(refused.code, 0);
    assert_eq!(r.git(&remote, &["rev-parse", "refs/heads/main"]), head);
}

#[cfg(unix)]
#[test]
fn stalled_fetch_and_push_share_a_deadline_and_retry_without_new_versions() {
    use aigit_plugin_kit::platform::{TimedOutput, run_with_timeout};
    use std::time::{Duration, Instant};
    let mut r = project("network");
    let dir = r.repo.clone();
    let server = r.root.join("server");
    fs::create_dir(&server).unwrap();
    for name in ["one", "two"] {
        let bare = server.join(name);
        r.git(
            &dir,
            &["init", "--bare", "-q", "-b", "main", bare.to_str().unwrap()],
        );
        r.aigit(
            &dir,
            &[
                "keep",
                "add",
                &format!("/{name}/"),
                "--sync",
                &format!("ssh://git@silent.invalid/{name}"),
            ],
        );
        r.write(&dir, &format!("{name}/item"), name);
    }
    // 模拟 SSH 已启动却一直等不到应答。恢复时把同一条连接转到临时裸库。
    r.set_env("KEEP_SERVER", server.to_str().unwrap());
    r.write_exec(
        r.bin_dir.join("ssh"),
        r#"#!/bin/sh
set -eu
for arg do command=$arg; done
case "$command" in
    *git-upload-pack*) op=fetch ;;
    *git-receive-pack*) op=push ;;
    *) exit 1 ;;
esac
case "$command" in
    */one*) repo=one ;;
    */two*) repo=two ;;
    *) exit 1 ;;
esac
if test -e "$KEEP_SERVER/$op"; then
    echo "$$ $PPID" >> "$KEEP_SERVER/pids"
    exec sleep 60
fi
if test "$op" = fetch; then
    exec git-upload-pack "$KEEP_SERVER/$repo"
fi
exec git-receive-pack "$KEEP_SERVER/$repo"
"#,
    );
    for (op, action) in [("fetch", "save"), ("push", "agent-event")] {
        fs::write(server.join(op), "").unwrap();
        let event = turn_end(&r, &dir).to_string();
        let mut cmd = r.command("aigit-keep", &dir);
        cmd.args([action, "--json"]);
        let start = Instant::now();
        let out = run_with_timeout(
            &mut cmd,
            Some(event.as_bytes()),
            Some(Duration::from_secs(5)),
        )
        .unwrap();
        let TimedOutput::Completed(out) = out else {
            panic!("{op} 未在五秒内返回")
        };
        eprintln!("{op} {:?}", start.elapsed());
        assert!(!out.status.success());
        let response: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(response["ok"], false);
        if op == "push" {
            assert_eq!(response["protocol"], 1);
            let warning = String::from_utf8_lossy(&out.stderr);
            assert!(
                warning.contains("/one/") && warning.contains("/two/"),
                "{warning}"
            );
        }
        assert_eq!(response["saved"], if op == "fetch" { 2 } else { 0 });
        assert_eq!(response["errors"].as_array().unwrap().len(), 2);
        for row in response["errors"].as_array().unwrap() {
            assert_eq!(row["error"], "offline");
        }
        let pids = fs::read_to_string(server.join("pids")).unwrap();
        assert_eq!(pids.lines().count(), 2);
        for pid in pids.split_whitespace() {
            let output = std::process::Command::new("ps")
                .args(["-p", pid, "-o", "stat="])
                .output()
                .unwrap();
            let stat = String::from_utf8_lossy(&output.stdout);
            assert!(
                stat.trim().is_empty() || stat.trim().starts_with('Z'),
                "{pid} still running: {stat}"
            );
        }
        fs::remove_file(server.join("pids")).unwrap();
        fs::remove_file(server.join(op)).unwrap();
        for name in ["one", "two"] {
            let log = r.aigit(&dir, &["keep", "log", &format!("/{name}/")]);
            assert_eq!(log["versions"].as_array().unwrap().len(), 1);
        }
    }
    let result = r.aigit(&dir, &["keep", "save"]);
    assert_eq!(result["saved"], 0);
    for name in ["one", "two"] {
        assert_eq!(r.git(&server.join(name), &["show", "main:item"]), name);
    }
}
