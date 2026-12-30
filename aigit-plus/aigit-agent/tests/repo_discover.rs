//! Repository discovery, `on-event` inside `.git`, `GIT_DIR`/`GIT_WORK_TREE`
//! override handling, `reftable` `head_fast`, symlink + `..` path containment,
//! and rejecting `.git/...` paths in `tell`.

use crate::common;

use common::{Scene, collect_git_trace};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Moved from `core_anywhere.rs`: repo-wide commands work directly inside `.git`.
#[test]
fn status_and_wake_token_run_in_the_git_directory() {
    let scene = Scene::new("discover-gitdir", &["a"]);
    scene.edit("a", "sa", "f.txt", "a\n");
    let gitdir = scene.repo.join(".git");
    let status = scene.agent(&gitdir, &["status", "--json"]);
    assert_eq!(status["ok"], true, "{status}");
    let dir = scene.dir("a").canonicalize().unwrap();
    let dirs: Vec<&str> = status["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["dir"].as_str())
        .collect();
    assert!(dirs.iter().any(|d| *d == dir.to_str().unwrap()), "{status}");
    let token = scene.agent(&gitdir, &["wake-token", "--json"]);
    assert_eq!(token["ok"], true, "{token}");
    // Telling is about one work directory: not the git directory.
    let told = scene.agent(
        &gitdir,
        &["tell", "--key", "k", "--todo", "--to", "s1", "--text", "x"],
    );
    assert_eq!(told["error"], "not_aigit", "{told}");
}

/// Moved from `core_anywhere.rs` + regression for #11 item 1: `on-event` running
/// inside `.git` recognizes the common dir directly with ZERO `git rev-parse` calls.
#[test]
fn on_event_in_the_git_directory_marks_dirs_with_zero_git_subprocesses() {
    let scene = Scene::new("on-event-zero-git", &["a"]);
    scene.edit("a", "sa", "f.txt", "a\n");
    let trace = scene.root.join("trace-on-event");
    fs::create_dir_all(&trace).unwrap();

    let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
    cmd.arg("on-event")
        .current_dir(scene.repo.join(".git"))
        .env_remove("AIGIT_DIR")
        .env("GIT_TRACE2_EVENT", &trace)
        .stdin(Stdio::piped());
    scene.env(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    let event = json!({"seq": 1, "kind": "main_advanced", "change": null});
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{event}").unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
    assert!(scene.state("a")["inbox"]["stirred"].is_u64());

    let gits = collect_git_trace(&trace);
    assert!(
        gits.is_empty(),
        "on-event inside .git must spawn 0 git rev-parse processes, got {gits:?}"
    );
}

#[test]
fn search_ceiling_stops_ascent_but_allows_the_starting_repository() {
    let scene = Scene::new("discover-ceiling", &[]);
    let src = scene.repo.join("src");
    for (start, ceiling, found) in [
        (&scene.repo, &scene.repo, true),
        (&src, &scene.repo, false),
        (&src, &scene.root, true),
    ] {
        let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
        scene.env(&mut cmd);
        let out = cmd
            .args(["status", "--json"])
            .current_dir(start)
            .env("GIT_CEILING_DIRECTORIES", ceiling)
            .output()
            .unwrap();
        let status: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            out.status.success(),
            found,
            "{start:?} {ceiling:?} {status}"
        );
        assert_eq!(status["ok"], found, "{status}");
        if !found {
            assert_eq!(status["error"], "not_aigit", "{status}");
        }
    }
}

/// Regression for #10 item 9 / #11 inconsistency #6: when `GIT_DIR` + `GIT_WORK_TREE`
/// are set from an outside cwd, `aigit-agent` asks git once with those vars preserved
/// and passes explicit `--git-dir=`/`--work-tree=` on subsequent git calls.
#[test]
fn git_dir_and_work_tree_env_discovery_succeeds_from_outside_cwd() {
    let scene = Scene::new("discover-env", &["a"]);
    scene.edit("a", "sa", "f.txt", "changed\n");
    let outside = scene.root.join("outside-cwd");
    fs::create_dir_all(&outside).unwrap();

    let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
    cmd.args(["status", "--json"])
        .current_dir(&outside)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("GIT_DIR", scene.repo.join(".git"))
        .env("GIT_WORK_TREE", &scene.repo);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "status via GIT_DIR+GIT_WORK_TREE failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["ok"], true, "{val}");
    assert!(!val["dirs"].as_array().unwrap().is_empty(), "{val}");

    let mut tok = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
    tok.args(["wake-token", "--json"])
        .current_dir(&outside)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut tok);
    tok.env("GIT_DIR", scene.repo.join(".git"))
        .env("GIT_WORK_TREE", &scene.repo);
    let tok_out = tok.output().unwrap();
    assert!(tok_out.status.success(), "{tok_out:?}");
    let tok_val: Value = serde_json::from_slice(&tok_out.stdout).unwrap();
    assert_eq!(tok_val["ok"], true, "{tok_val}");
}

/// Regression for #10 inconsistency #6: on a `reftable` repository
/// (`extensions.refStorage = reftable`), `head_fast` falls back to `git rev-parse`,
/// so `state.repo.head` and `agent_heads` are populated (not `null`).
#[test]
fn reftable_repo_records_head_via_git_fallback() {
    let scene = Scene::new("discover-reftable", &[]);
    let rt_repo = scene.root.join("rt");
    fs::create_dir_all(&rt_repo).unwrap();
    let mut init = Command::new("git");
    init.current_dir(&rt_repo)
        .args(["init", "-q", "-b", "main", "--ref-format=reftable"]);
    scene.env(&mut init);
    if !init.status().unwrap().success() {
        return; // Older git without reftable support.
    }
    scene.git(&rt_repo, &["config", "user.name", "tester"]);
    scene.git(&rt_repo, &["config", "user.email", "t@example.com"]);
    fs::write(rt_repo.join("f.txt"), "hello\n").unwrap();
    scene.git(&rt_repo, &["add", "."]);
    scene.git(&rt_repo, &["commit", "-qm", "init"]);
    let expected_head = scene.git(&rt_repo, &["rev-parse", "HEAD"]);
    let aigit_init = scene.aigit_quiet(&rt_repo, &["init"]);
    if aigit_init["ok"] != true {
        return;
    }
    scene.aigit_quiet(&rt_repo, &["queue", "run"]);
    scene.git(
        &rt_repo,
        &[
            "config",
            "--local",
            "aigit-agent.host.agy.path",
            common::agy_bin().to_str().unwrap(),
        ],
    );

    let pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "c-rt",
        "cwd": rt_repo,
        "workspacePaths": [rt_repo],
    });
    let out = scene.host_hook("agy", "PreInvocation", &pre);
    assert!(out.status.success(), "{out:?}");

    let dirs_dir = rt_repo.join(".git/aigit/agent/dirs");
    let state_file = fs::read_dir(&dirs_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.extension().is_some_and(|ext| ext == "json")
                && !p.to_string_lossy().ends_with(".seen.json")
        })
        .expect("state file created in reftable repo");
    let st: Value = serde_json::from_slice(&fs::read(state_file).unwrap()).unwrap();
    assert_eq!(
        st["repo"]["head"].as_str(),
        Some(expected_head.as_str()),
        "reftable repo must populate repo.head: {st}"
    );
    assert_eq!(
        st["session"]["agent_heads"][""].as_str(),
        Some(expected_head.as_str()),
        "reftable repo must populate agent_heads for reread_after_move: {st}"
    );
}

/// Regression for #10 inconsistency #5: `tell` rejects `.git` and `.git/...` paths
/// because hooks ignore `.git/` and words hung there would never trigger.
#[test]
fn tell_rejects_dot_git_paths() {
    let scene = Scene::new("tell-dotgit", &["a"]);
    for bad in [".git", ".git/config", "./.git/HEAD", r".git\index"] {
        let res = scene.agent(
            &scene.dir("a"),
            &[
                "tell",
                "--key",
                "k",
                "--path",
                bad,
                "--to",
                "s1",
                "--text",
                "never fires",
            ],
        );
        assert_eq!(res["ok"], false, "expected error for {bad}: {res}");
        assert_eq!(res["error"], "usage", "expected usage for {bad}: {res}");
        assert!(
            res["message"].as_str().unwrap_or("").contains(".git"),
            "error should explain .git rejection for {bad}: {res}"
        );
    }
}

/// Regression for #10 inconsistency #3: `relative_to` and `same_dir` resolve
/// symlinks before collapsing `..` so `symlink/..` cannot misclassify outside paths.
#[cfg(unix)]
#[test]
fn symlink_parent_dir_path_resolution_does_not_misclassify_outside_files() {
    let scene = Scene::new("sym-dotdot", &["a"]);
    let wt = scene.dir("a");
    let outside = scene.root.join("outside-real");
    let outside_nested = outside.join("nested");
    fs::create_dir_all(&outside_nested).unwrap();
    fs::write(outside.join("secret.txt"), "top secret\n").unwrap();

    // Symlink inside worktree pointing outside -> `wt/esc/../secret.txt` resolves outside `wt`.
    let esc_link = wt.join("esc");
    std::os::unix::fs::symlink(&outside_nested, &esc_link).unwrap();
    assert_eq!(
        aigit_agent::core::place::relative_to(&wt, &esc_link.join("..").join("secret.txt")),
        None,
        "symlink/.. escaping worktree must NOT resolve as inside worktree"
    );

    // Symlink outside worktree pointing into `wt/src` -> `in_link/../f.txt` resolves to `f.txt`.
    let in_link = scene.root.join("into-src");
    std::os::unix::fs::symlink(wt.join("src"), &in_link).unwrap();
    assert_eq!(
        aigit_agent::core::place::relative_to(&wt, &in_link.join("..").join("f.txt")).as_deref(),
        Some("f.txt")
    );
}

#[test]
fn aigit_dir_env_is_always_ignored_in_favor_of_common_aigit() {
    let scene = Scene::new("ignore-aigit-dir", &["a"]);
    let custom = scene.repo.join(".git").join("custom-aigit-data");
    fs::create_dir_all(custom.join("hooks")).unwrap();

    let run_with_dir = |cwd: &Path, env_dir: &Path, args: &[&str]| {
        let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        scene.env(&mut cmd);
        cmd.env("AIGIT_DIR", env_dir);
        cmd.output().unwrap()
    };

    assert!(
        run_with_dir(&scene.dir("a"), &custom, &["--json", "wake-token"])
            .status
            .success()
    );
    assert!(scene.data().join("agent/wake-token").is_file());
    assert!(!custom.join("agent/wake-token").exists());

    assert!(
        run_with_dir(
            &scene.dir("a"),
            &custom,
            &[
                "tell",
                "--key",
                "k",
                "--todo",
                "--to",
                "s1",
                "--text",
                "common dir"
            ],
        )
        .status
        .success()
    );
    assert!(scene.data().join("agent/dirs").is_dir());
    assert!(!custom.join("agent/dirs").exists());

    let st = run_with_dir(&scene.dir("a"), &custom, &["--json", "status"]);
    assert!(st.status.success(), "{st:?}");
    let parsed: Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(parsed["held"].as_array().map(Vec::len), Some(1), "{parsed}");

    let foreign = scene.root.join("other-repo-aigit");
    fs::create_dir_all(foreign.join("hooks")).unwrap();
    assert!(
        run_with_dir(&scene.dir("a"), &foreign, &["--json", "wake-token"])
            .status
            .success()
    );
    assert!(scene.data().join("agent/wake-token").is_file());
    assert!(!foreign.join("agent/wake-token").exists());

    let mut ev_cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
    ev_cmd
        .arg("on-event")
        .current_dir(scene.repo.join(".git"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut ev_cmd);
    ev_cmd.env("AIGIT_DIR", &foreign);
    let mut ev_child = ev_cmd.spawn().unwrap();
    let ev_line = json!({"kind": "main_advanced", "data": {"to": "1111111"}}).to_string() + "\n";
    ev_child
        .stdin
        .take()
        .unwrap()
        .write_all(ev_line.as_bytes())
        .unwrap();
    assert!(ev_child.wait_with_output().unwrap().status.success());
    assert!(!foreign.join("agent").exists());

    let plain = scene.root.join("plain-repo");
    fs::create_dir_all(&plain).unwrap();
    scene.git(&plain, &["init", "-q", "-b", "main"]);
    let plain_st = run_with_dir(&plain, &scene.data(), &["--json", "status"]);
    assert!(!plain_st.status.success(), "{plain_st:?}");
    let plain_val: Value = serde_json::from_slice(&plain_st.stdout).unwrap();
    assert_eq!(plain_val["error"], "not_aigit", "{plain_val}");
}
