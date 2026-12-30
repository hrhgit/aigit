//! The git aigit starts, and the merge-cache key it takes from that git, are
//! the same inside a git hook (git's helper directory `GIT_EXEC_PATH` put in
//! front of `PATH`) and outside one. A file named `git` that cannot be
//! started and an empty `PATH` entry (the current directory) do not count
//! (复审二轮 R-06/R-25/R-26). The search itself is unit-tested in
//! `platform_util.rs` (`git_helper_dir_in_front_of_path_is_skipped`).
#![cfg(unix)]
use super::tree_of;
use crate::common::{Lab, aigit_bin, helper_version, test_path, write_exec};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// The system git every test uses.
fn real_git() -> PathBuf {
    std::env::split_paths(&test_path([]))
        .map(|dir| dir.join("git"))
        .find(|p| p.is_file())
        .expect("git on PATH")
}

/// A `git` in `dir` that notes each call in `dir/calls` and runs the real git.
fn noting_git(dir: &Path) -> PathBuf {
    let log = dir.join("calls");
    let script = format!(
        "#!/bin/sh\necho \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
        log.display(),
        real_git().display()
    );
    write_exec(&dir.join("git"), &script);
    log
}

fn path_of(front: &[&str]) -> OsString {
    let mut path = OsString::from(front.join(":"));
    path.push(":");
    path.push(test_path([]));
    path
}

/// Run one request in `dir` with this `PATH` and `GIT_EXEC_PATH`; returns
/// the merge-cache key the center then holds.
fn key_after(lab: &Lab, dir: &Path, path: &OsString, exec: Option<&Path>, req: &Value) -> String {
    let mut c = lab.command(aigit_bin(), dir);
    c.args(["--json", "request"])
        .env("AIGIT_NO_RUNNER", "1")
        .env("PATH", path)
        .env_remove("GIT_EXEC_PATH");
    if let Some(exec) = exec {
        c.env("GIT_EXEC_PATH", exec);
    }
    let mut child = c
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(req.to_string().as_bytes()).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{req}: {said} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    merge_rules(lab)
}

fn merge_rules(lab: &Lab) -> String {
    crate::common::native_json(
        lab,
        &crate::common::native_key(1, &[crate::common::NativeKeyPart::Text("merge_rules")]),
    )
    .and_then(|v| v.as_str().map(str::to_owned))
    .unwrap()
}

fn cached_keys(lab: &Lab) -> Vec<String> {
    crate::common::native_json_rows(lab, 30)
        .into_iter()
        .map(|(key, _)| crate::common::native_key_texts(&key, 4)[0].clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn calls(log: &Path) -> String {
    fs::read_to_string(log).unwrap_or_default()
}

// 钩子里（GIT_EXEC_PATH 排在 PATH 前面）和钩子外，aigit 起的是同一个 git，算出的
// 合并缓存键一样，缓存不被清；PATH 前面一个不能执行的 git 文件、一个空项都不算数
// （复审二轮 R-06/R-25/R-26）。
#[test]
fn hook_helper_dir_unrunnable_git_and_empty_entry_keep_the_merge_key() {
    let lab = Lab::new("r06-git-program");
    let repo = lab.repo();
    let (bin, helper, plain) = (
        lab.root.join("gitbin"),
        lab.root.join("helper"),
        lab.root.join("plain"),
    );
    let bin_calls = noting_git(&bin);
    let helper_calls = noting_git(&helper);
    fs::create_dir_all(&plain).unwrap();
    fs::write(plain.join("git"), "not a program\n").unwrap();
    // The helper directory as the current directory, for the empty entry.
    let here = repo.join("here");
    fs::create_dir_all(&here).unwrap();
    noting_git(&here);

    let m0 = lab.main();
    let ours = tree_of(
        &lab,
        &helper_version(&lab, &"1".repeat(32), &m0, &m0, "a.txt", "ours\n"),
    );
    // Each merge asked is new, so git really merges it.
    let merge = |n: usize| {
        let file = format!("b{n}.txt");
        let theirs = helper_version(&lab, &"2".repeat(32), &m0, &m0, &file, "theirs\n");
        json!({"protocol": 2, "op": "merge", "base": m0, "tree": ours, "theirs": theirs})
    };
    let (bin_s, helper_s) = (bin.to_str().unwrap(), helper.to_str().unwrap());

    let outside = key_after(&lab, &repo, &path_of(&[bin_s]), None, &merge(1));
    assert!(
        calls(&bin_calls).contains("merge-tree"),
        "{}",
        calls(&bin_calls)
    );
    assert_eq!(cached_keys(&lab), vec![outside.clone()]);

    // Inside a hook git puts its helper directory in front, once per nesting level.
    let hooked = path_of(&[helper_s, helper_s, bin_s]);
    let bin_before = calls(&bin_calls).len();
    let inside = key_after(&lab, &repo, &hooked, Some(&helper), &merge(2));
    assert_eq!(inside, outside, "merge key differs inside a hook");
    // (The git library may still ask the git on PATH where its installation
    // config is; no merge runs there.)
    assert!(
        !calls(&helper_calls).contains("merge-tree"),
        "the git in the helper directory merged, keyed as another one: {}",
        calls(&helper_calls)
    );
    assert!(calls(&bin_calls)[bin_before..].contains("merge-tree"));
    assert_eq!(cached_keys(&lab), vec![outside.clone()]);

    // A file named git that cannot be started is not git.
    let unrunnable = path_of(&[plain.to_str().unwrap(), bin_s]);
    let key = key_after(
        &lab,
        &repo,
        &unrunnable,
        None,
        &json!({"protocol": 2, "op": "main"}),
    );
    assert_eq!(key, outside, "an unrunnable git file changed the merge key");
    assert_eq!(cached_keys(&lab), vec![outside.clone()]);

    // An empty entry is the current directory: not where git is, inside a hook or not.
    let empty_front = path_of(&["", bin_s]);
    let main = json!({"protocol": 2, "op": "main"});
    for exec in [Some(here.as_path()), None] {
        let key = key_after(&lab, &here, &empty_front, exec, &main);
        assert_eq!(key, outside, "empty PATH entry (exec {exec:?})");
    }
    assert_eq!(cached_keys(&lab), vec![outside]);
}
