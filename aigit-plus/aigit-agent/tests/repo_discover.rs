//! Repository discovery, `on-event` inside `.git`, `GIT_DIR`/`GIT_WORK_TREE`
//! override handling, `reftable` `head_fast`, symlink + `..` path containment,
//! and rejecting `.git/...` paths in `tell`.

mod common;

use common::Scene;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn collect_trace_git_cmds(trace_dir: &Path) -> Vec<String> {
    let mut gits = Vec::new();
    for entry in fs::read_dir(trace_dir).unwrap().flatten() {
        for line in fs::read_to_string(entry.path()).unwrap_or_default().lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if event["event"] != "start" {
                continue;
            }
            let Some(argv) = event["argv"].as_array() else {
                continue;
            };
            let mut words = argv.iter().skip(1).filter_map(Value::as_str);
            while let Some(word) = words.next() {
                if word == "-C" || word == "-c" {
                    words.next();
                } else if !word.starts_with('-') {
                    gits.push(word.to_string());
                    break;
                }
            }
        }
    }
    gits.sort();
    gits
}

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
    let told = scene.agent(&gitdir, &["tell", "--key", "k", "--todo", "--text", "x"]);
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

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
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

    let gits = collect_trace_git_cmds(&trace);
    assert!(
        gits.is_empty(),
        "on-event inside .git must spawn 0 git rev-parse processes, got {gits:?}"
    );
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

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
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

    let mut tok = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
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
    let aigit_init = scene.aigit(&rt_repo, &["init"]);
    if aigit_init["ok"] != true {
        return;
    }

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
            &["tell", "--key", "k", "--path", bad, "--text", "never fires"],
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
