//! Trust-invalidation fallbacks and crash recovery for `publish --path`
//! (docs/core/acceptance/README.md #79, #80).
mod common;

use common::Lab;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn publish_tree(lab: &Lab, dir: &Path, paths: &[String], title: &str) -> (String, String) {
    let mut args = vec!["publish".to_string()];
    for path in paths {
        args.push("--path".to_string());
        args.push(path.clone());
    }
    args.push("--title".to_string());
    args.push(title.to_string());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = lab.run(dir, &args, &[], None);
    assert_eq!(result.code, 0, "{} {}", result.out, result.err);
    let commit = result.json["published"].as_str().unwrap().to_string();
    let tree = lab.git(dir, &["show", "-s", "--format=%T", &commit]);
    (tree, result.json["snapshot"].as_str().unwrap().to_string())
}

fn full_publish_tree(lab: &Lab, dir: &Path, title: &str) -> String {
    publish_tree(lab, dir, &[], title).0
}

fn published_file(lab: &Lab, dir: &Path, result: &Value, file: &str) -> String {
    let commit = result["published"].as_str().unwrap();
    lab.git(dir, &["show", &format!("{commit}:{file}")])
}

#[test]
fn first_path_publish_uses_a_full_scan_and_subsequent_uses_saved_index() {
    let lab = Lab::new("paths-first-then-saved");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first version\n");
    let first = lab.ok(&work, &["publish", "--path", "f.txt"]);
    assert_eq!(first["snapshot"], "full");
    assert_eq!(
        published_file(&lab, &work, &first, "f.txt"),
        "first version"
    );

    lab.write(&work, "f.txt", "second version\n");
    let second = lab.ok(&work, &["publish", "--path", "f.txt"]);
    assert_eq!(second["snapshot"], "paths");
    assert_eq!(
        published_file(&lab, &work, &second, "f.txt"),
        "second version"
    );
}

#[test]
fn path_publish_falls_back_when_private_index_is_missing() {
    let lab = Lab::new("paths-no-index");
    let fast = lab.connect("fast");
    lab.write(&fast, "f.txt", "first\n");
    full_publish_tree(&lab, &fast, "first");
    let gitdir = PathBuf::from(lab.git(&fast, &["rev-parse", "--absolute-git-dir"]));
    fs::remove_file(gitdir.join("aigit-index")).unwrap();
    lab.write(&fast, "f.txt", "second\n");
    let result = lab.ok(&fast, &["publish", "--path", "f.txt"]);
    assert_eq!(result["snapshot"], "full");
    assert_eq!(published_file(&lab, &fast, &result, "f.txt"), "second");
}

#[test]
fn path_publish_falls_back_when_recorded_head_or_base_changes() {
    // HEAD moved by a commit.
    let lab = Lab::new("paths-head-changed");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first\n");
    full_publish_tree(&lab, &work, "first");
    lab.git(&work, &["commit", "--allow-empty", "-q", "-m", "move head"]);
    lab.write(&work, "f.txt", "second\n");
    let result = lab.ok(&work, &["publish", "--path", "f.txt"]);
    assert_eq!(result["snapshot"], "full");
    assert_eq!(published_file(&lab, &work, &result, "f.txt"), "second");

    // Base moved when refs/aigit/main caught up to HEAD.
    let lab = Lab::new("paths-base-changed");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "committed change\n");
    lab.git(&work, &["add", "-A"]);
    lab.git(&work, &["commit", "-q", "-m", "work commit"]);
    full_publish_tree(&lab, &work, "first");
    let head = lab.git(&work, &["rev-parse", "HEAD"]);
    lab.git(&work, &["update-ref", "refs/aigit/main", &head]);
    lab.write(&work, "f.txt", "after base move\n");
    let result = lab.ok(&work, &["publish", "--path", "f.txt"]);
    assert_eq!(result["snapshot"], "full");
    assert_eq!(
        published_file(&lab, &work, &result, "f.txt"),
        "after base move"
    );
}

#[test]
fn path_publish_falls_back_when_saved_state_trust_breaks() {
    let cases: [(&str, &str, Value); 4] = [
        ("tree", "index_tree", json!("not-the-recorded-tree")),
        ("version", "last_version", Value::Null),
        ("base", "last_base", json!("different-base")),
        ("index-base", "index_base", json!("different-base")),
    ];
    for (label, field, value) in cases {
        let lab = Lab::new(&format!("paths-state-{label}"));
        let work = lab.connect("work");
        lab.write(&work, "f.txt", "first\n");
        full_publish_tree(&lab, &work, "first");
        let gitdir = PathBuf::from(lab.git(&work, &["rev-parse", "--absolute-git-dir"]));
        let state_path = gitdir.join("aigit-work.json");
        let mut state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
        state[field] = value;
        fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
        lab.write(&work, "f.txt", "second\n");
        let result = lab.ok(&work, &["publish", "--path", "f.txt"]);
        assert_eq!(result["snapshot"], "full", "field={field}");
        assert_eq!(
            published_file(&lab, &work, &result, "f.txt"),
            "second",
            "field={field}"
        );
    }
}

#[test]
fn path_publish_falls_back_when_saved_change_is_missing() {
    let lab = Lab::new("paths-no-change");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first\n");
    full_publish_tree(&lab, &work, "first");
    let gitdir = PathBuf::from(lab.git(&work, &["rev-parse", "--absolute-git-dir"]));
    let state_path = gitdir.join("aigit-work.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    let id = state["change"].take();
    fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    // End the original binding. There is no attached change to restore.
    let closed = lab.request(serde_json::json!({"op":"close", "change":id, "reason":"abandoned"}));
    assert_eq!(closed.code, 0, "{}", closed.out);
    lab.write(&work, "f.txt", "second\n");
    let result = lab.run(
        &work,
        &["publish", "--path", "f.txt"],
        &[("AIGIT_FAILPOINT", "publish_paths_index")],
        None,
    );
    assert_eq!(result.code, 0, "{} {}", result.out, result.err);
    assert_eq!(result.json["snapshot"], "full");
    assert_eq!(published_file(&lab, &work, &result.json, "f.txt"), "second");
}

#[test]
fn path_publish_falls_back_for_missing_unindexed_paths() {
    let lab = Lab::new("paths-missing");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "seed\n");
    full_publish_tree(&lab, &work, "seed");
    // Unchanged worktree with a missing unindexed path: falls back and publishes nothing.
    let noop = lab.ok(&work, &["publish", "--path", "absent.txt"]);
    assert_eq!(noop["snapshot"], "full");
    assert!(noop["published"].is_null());

    // Changed file alongside a missing unindexed path: falls back and publishes the change.
    lab.write(&work, "f.txt", "second version\n");
    let result = lab.ok(
        &work,
        &["publish", "--path", "f.txt", "--path", "absent.txt"],
    );
    assert_eq!(result["snapshot"], "full");
    assert_eq!(
        published_file(&lab, &work, &result, "f.txt"),
        "second version"
    );
}

#[test]
fn path_publish_with_only_ignored_path_falls_back_to_full_scan() {
    let lab = Lab::new("paths-ignored-only");
    let work = lab.connect("work");
    lab.write(&work, ".gitignore", "ignored-dir/\n");
    lab.write(&work, "seed.txt", "seed\n");
    lab.write(&work, "other.txt", "before\n");
    full_publish_tree(&lab, &work, "seed");
    lab.write(&work, "ignored-dir/local.txt", "ignored\n");
    lab.write(&work, "other.txt", "unlisted\n");
    let result = lab.ok(&work, &["publish", "--path", "ignored-dir/local.txt"]);
    assert_eq!(result["snapshot"], "full");
    let commit = result["published"].as_str().unwrap();
    assert_eq!(
        lab.git(&work, &["show", &format!("{commit}:other.txt")]),
        "unlisted"
    );
    let tree_files = lab.git(&work, &["ls-tree", "-r", "--name-only", commit]);
    assert!(
        !tree_files.lines().any(|f| f == "ignored-dir/local.txt"),
        "ignored file must not be in published tree: {tree_files}"
    );
}

#[test]
fn path_publish_falls_back_when_gitignore_or_gitattributes_changes() {
    let lab = Lab::new("paths-ignore-rule-change");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, ".gitignore", "local.txt\n");
        lab.write(dir, "seed.txt", "seed\n");
        full_publish_tree(&lab, dir, "seed");
        lab.write(dir, "local.txt", "ignored before\n");
        let initial = lab.ok(dir, &["publish"]);
        assert_eq!(initial["snapshot"], "full");
        lab.write(dir, ".gitignore", "# no ignored files\n");
    }
    let partial = publish_tree(&lab, &fast, &[".gitignore".to_string()], "ignore update");
    let complete = full_publish_tree(&lab, &full, "ignore update full");
    assert_eq!(partial.1, "full");
    assert_eq!(partial.0, complete);

    let lab = Lab::new("paths-attribute-rule-change");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, ".gitattributes", "text.txt -text\n");
        lab.write(dir, "text.txt", "one\r\ntwo\r\n");
        full_publish_tree(&lab, dir, "seed");
        lab.write(dir, ".gitattributes", "text.txt text\n");
        lab.write(dir, "text.txt", "a longer line\r\nand another\r\n");
    }
    let partial = publish_tree(
        &lab,
        &fast,
        &[".gitattributes".to_string()],
        "attributes update",
    );
    let complete = full_publish_tree(&lab, &full, "attributes update full");
    assert_eq!(partial.1, "full");
    assert_eq!(partial.0, complete);
}

// S2/L2/L7: `publish --path <目录>`（含 `--path .`）在 write_tree 前按目录 pathspec 就地清理
// 新被忽略的已索引文件：不漏掉自身被忽略的 `.gitignore`、不带入目录外未声明修改、不回退双扫也不留悬空树；
// 删除 `.gitignore` 或改 `.gitattributes` 同样在目录快路径内与完整扫描一致。
#[test]
fn path_publish_on_directory_handles_rule_file_changes_in_place() {
    // 1. Directory pathspec `--path sub` with a newly added `sub/.gitignore`,
    //    plus an unlisted edit outside `sub/` that must NOT be pulled in.
    let lab = Lab::new("paths-dir-gitignore");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, "sub/a.txt", "keep\n");
        lab.write(dir, "sub/local.tmp", "temp\n");
        full_publish_tree(&lab, dir, "seed");
        lab.write(dir, "sub/.gitignore", "local.tmp\n");
    }
    lab.write(&fast, "outside_unlisted.txt", "unlisted\n");
    let (partial_tree, mode) = publish_tree(&lab, &fast, &["sub".to_string()], "add gitignore");
    let complete_tree = full_publish_tree(&lab, &full, "add gitignore full");
    assert_eq!(mode, "paths", "directory --path stays on path-scoped scan");
    assert_eq!(partial_tree, complete_tree);
    let listed = lab.git(&fast, &["ls-tree", "-r", "--name-only", &partial_tree]);
    assert!(
        !listed.lines().any(|p| p == "sub/local.tmp"),
        "newly ignored file must not leak into published tree: {listed}"
    );
    assert!(
        !listed.lines().any(|p| p == "outside_unlisted.txt"),
        "edits outside sub/ must not be pulled in: {listed}"
    );
    assert!(listed.lines().any(|p| p == "sub/.gitignore"), "{listed}");

    // Deleting `sub/.gitignore` brings `sub/local.tmp` back in under `--path sub` (L7).
    fs::remove_file(fast.join("sub/.gitignore")).unwrap();
    fs::remove_file(full.join("sub/.gitignore")).unwrap();
    let (del_tree, del_mode) = publish_tree(&lab, &fast, &["sub".to_string()], "rm gitignore");
    let del_full = full_publish_tree(&lab, &full, "rm gitignore full");
    assert_eq!(del_mode, "paths");
    assert_eq!(del_tree, del_full);
    let listed = lab.git(&fast, &["ls-tree", "-r", "--name-only", &del_tree]);
    assert!(listed.lines().any(|p| p == "sub/local.tmp"), "{listed}");

    // 2. Root directory pathspec `--path .` with modified `sub/.gitignore` ignoring another file.
    fs::remove_file(fast.join("outside_unlisted.txt")).unwrap();
    for dir in [&fast, &full] {
        lab.write(dir, "sub/drop.log", "drop\n");
    }
    publish_tree(&lab, &fast, &["sub/drop.log".to_string()], "track log");
    full_publish_tree(&lab, &full, "track log full");
    for dir in [&fast, &full] {
        lab.write(dir, "sub/.gitignore", "local.tmp\ndrop.log\n");
    }
    let (dot_tree, dot_mode) = publish_tree(&lab, &fast, &[".".to_string()], "dot gitignore");
    let dot_full = full_publish_tree(&lab, &full, "dot gitignore full");
    assert_eq!(dot_mode, "paths");
    assert_eq!(dot_tree, dot_full);
    let listed = lab.git(&fast, &["ls-tree", "-r", "--name-only", &dot_tree]);
    assert!(
        !listed.lines().any(|p| p == "sub/drop.log"),
        "newly ignored file must not leak under --path .: {listed}"
    );

    // 3. Directory pathspec `--path sub` with a `.gitattributes` change.
    let lab = Lab::new("paths-dir-gitattributes");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, "sub/.gitattributes", "text.txt -text\n");
        lab.write(dir, "sub/text.txt", "one\r\ntwo\r\n");
        full_publish_tree(&lab, dir, "seed");
        lab.write(dir, "sub/.gitattributes", "text.txt text\n");
        lab.write(dir, "sub/text.txt", "longer\r\nlines\r\n");
    }
    let (attr_tree, attr_mode) = publish_tree(&lab, &fast, &["sub".to_string()], "dir attrs");
    let attr_full = full_publish_tree(&lab, &full, "dir attrs full");
    assert_eq!(attr_mode, "paths");
    assert_eq!(attr_tree, attr_full);
}

// S2 + L14: 自身被忽略的 `sub/.gitignore`（根 `.*`+`!/.gitignore`、自忽略、`.git/info/exclude`）
// 以及父/根 `.gitignore`、`.git/info/exclude`、`core.excludesFile`、`git rm --cached` 变更后，
// `publish --path sub` 均必须把新忽略文件从索引中剔除。
#[test]
fn path_publish_on_directory_drops_files_ignored_by_hidden_or_external_rules() {
    // Case A (S2): root `.*` + `!/.gitignore` hides `sub/.gitignore`.
    let lab = Lab::new("paths-s2-dot-star");
    let w = lab.connect("w");
    lab.write(&w, ".gitignore", ".*\n!/.gitignore\n");
    lab.write(&w, "sub/a.txt", "a0\n");
    lab.write(&w, "sub/local.tmp", "tmp\n");
    full_publish_tree(&lab, &w, "seed");
    lab.write(&w, "sub/.gitignore", "local.tmp\n");
    lab.write(&w, "sub/a.txt", "a1\n");
    let fsck_before = lab.git(&lab.repo(), &["fsck", "--dangling", "--no-progress"]);
    let dangling_before = fsck_before
        .lines()
        .filter(|l| l.starts_with("dangling tree "))
        .count();
    let (tree, mode) = publish_tree(&lab, &w, &["sub".to_string()], "s2 dot star");
    let fsck_after = lab.git(&lab.repo(), &["fsck", "--dangling", "--no-progress"]);
    let dangling_after = fsck_after
        .lines()
        .filter(|l| l.starts_with("dangling tree "))
        .count();
    assert_eq!(
        dangling_after, dangling_before,
        "directory --path with .gitignore must not leave a dangling tree: {fsck_after}"
    );
    assert_eq!(mode, "paths");
    let listed = lab.git(&w, &["ls-tree", "-r", "--name-only", &tree]);
    assert!(
        !listed.lines().any(|p| p == "sub/local.tmp"),
        "self/parent-ignored sub/.gitignore must drop sub/local.tmp: {listed}"
    );
    assert!(listed.lines().any(|p| p == "sub/a.txt"), "{listed}");

    // Case B (S2): self-ignoring `sub/.gitignore` (`.gitignore\nlocal.tmp\n`).
    let lab = Lab::new("paths-s2-self-ignore");
    let w = lab.connect("w");
    lab.write(&w, "sub/a.txt", "a0\n");
    lab.write(&w, "sub/local.tmp", "tmp\n");
    full_publish_tree(&lab, &w, "seed");
    lab.write(&w, "sub/.gitignore", ".gitignore\nlocal.tmp\n");
    lab.write(&w, "sub/a.txt", "a1\n");
    let (tree, mode) = publish_tree(&lab, &w, &["sub".to_string()], "s2 self");
    assert_eq!(mode, "paths");
    let listed = lab.git(&w, &["ls-tree", "-r", "--name-only", &tree]);
    assert!(
        !listed.lines().any(|p| p == "sub/local.tmp"),
        "self-ignoring sub/.gitignore must drop sub/local.tmp: {listed}"
    );
}

#[test]
fn path_publish_on_directory_rechecks_external_excludes_and_forced_files() {
    // Case C (L14): root `.gitignore`, `.git/info/exclude`, and `core.excludesFile`.
    let lab = Lab::new("paths-l14-external-rules");
    let w = lab.connect("w");
    lab.write(&w, "sub/a.txt", "a0\n");
    lab.write(&w, "sub/from_root.tmp", "1\n");
    lab.write(&w, "sub/from_info.tmp", "2\n");
    lab.write(&w, "sub/from_excl.tmp", "3\n");
    full_publish_tree(&lab, &w, "seed");

    lab.write(&w, ".gitignore", "from_root.tmp\n");
    let (tree, mode) = publish_tree(&lab, &w, &["sub".to_string()], "root gitignore");
    assert_eq!(mode, "paths");
    let listed = lab.git(&w, &["ls-tree", "-r", "--name-only", &tree]);
    assert!(
        !listed.lines().any(|p| p == "sub/from_root.tmp"),
        "{listed}"
    );

    let info_exclude = lab.repo().join(".git/info/exclude");
    fs::create_dir_all(info_exclude.parent().unwrap()).unwrap();
    fs::write(&info_exclude, "from_info.tmp\n").unwrap();
    let (tree, mode) = publish_tree(&lab, &w, &["sub".to_string()], "info exclude");
    assert_eq!(mode, "paths");
    let listed = lab.git(&w, &["ls-tree", "-r", "--name-only", &tree]);
    assert!(
        !listed.lines().any(|p| p == "sub/from_info.tmp"),
        "{listed}"
    );

    let global_excl = lab.root.join("my-excludes");
    fs::write(&global_excl, "from_excl.tmp\n").unwrap();
    lab.git(
        &w,
        &["config", "core.excludesFile", global_excl.to_str().unwrap()],
    );
    let (tree, mode) = publish_tree(&lab, &w, &["sub".to_string()], "excludesFile");
    assert_eq!(mode, "paths");
    let listed = lab.git(&w, &["ls-tree", "-r", "--name-only", &tree]);
    assert!(
        !listed.lines().any(|p| p == "sub/from_excl.tmp"),
        "{listed}"
    );

    // Case D (L14): `git add -f` before first snapshot, then `git rm --cached` + `publish --path sub`.
    let w2 = lab.connect("w2");
    lab.write(&w2, "sub/forced.tmp", "secret\n");
    lab.write(&w2, "sub/.gitignore", "forced.tmp\n");
    lab.git(&w2, &["add", "-f", "sub/forced.tmp"]);
    let (tree, _) = publish_tree(&lab, &w2, &[], "force-added");
    let listed = lab.git(&w2, &["ls-tree", "-r", "--name-only", &tree]);
    assert!(listed.lines().any(|p| p == "sub/forced.tmp"), "{listed}");
    lab.git(&w2, &["rm", "-q", "--cached", "sub/forced.tmp"]);
    let (tree, mode) = publish_tree(&lab, &w2, &["sub".to_string()], "after rm cached");
    assert_eq!(mode, "paths");
    let listed = lab.git(&w2, &["ls-tree", "-r", "--name-only", &tree]);
    assert!(
        !listed.lines().any(|p| p == "sub/forced.tmp"),
        "git rm --cached ignored file must be dropped by publish --path sub: {listed}"
    );
}

// M21: 非 UTF-8 未跟踪文件被 `publish` 拒绝（或在索引更新后中途崩溃滞留 `aigit-index`）后，
// 写入 `.gitignore` 屏蔽它，`publish`、`publish --path`、`sync`、`abandon` 都必须能正常脱困。
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn non_utf8_untracked_file_ignored_later_does_not_deadlock_workdir() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    for (label, poison_with_failpoint) in [("rejected", false), ("crashed-index", true)] {
        let lab = Lab::new(&format!("m21-non-utf8-{label}"));
        let w = lab.connect("w");
        lab.write(&w, "sub/ok.txt", "ok\n");
        full_publish_tree(&lab, &w, "seed");

        let bad = OsString::from_vec(b"bad\xff.tmp".to_vec());
        fs::write(w.join("sub").join(&bad), b"x\n").unwrap();
        if poison_with_failpoint {
            // Leave bad\xff.tmp inside aigit-index directly by crashing right before kernel reject.
            let crashed = lab.run(
                &w,
                &["publish"],
                &[("AIGIT_FAILPOINT", "publish_full_index")],
                None,
            );
            assert_eq!(crashed.code, 86, "{label}");
        } else {
            let rejected = lab.run(&w, &["publish"], &[], None);
            assert_eq!(rejected.code, 1, "{label}: {}", rejected.out);
            assert_eq!(rejected.json["error"], "path", "{label}: {}", rejected.out);
        }

        // Ignore the non-UTF-8 file via sub/.gitignore: every command must recover cleanly.
        lab.write(&w, "sub/.gitignore", "*.tmp\n");
        lab.write(&w, "sub/ok.txt", "ok2\n");
        let p_dir = lab.ok(&w, &["publish", "--path", "sub"]);
        assert!(p_dir["published"].is_string(), "{label}: {p_dir}");
        lab.write(&w, "sub/ok.txt", "ok3\n");
        let p_full = lab.ok(&w, &["publish"]);
        assert!(p_full["published"].is_string(), "{label}: {p_full}");
        lab.ok(&w, &["sync"]);
        lab.ok(&w, &["abandon"]);
    }
}

#[test]
fn status_preserves_the_trusted_index_for_a_later_path_publish() {
    let lab = Lab::new("paths-status-preserves-index");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, "f.txt", "first\n");
        full_publish_tree(&lab, dir, "first");
    }
    let gitdir = PathBuf::from(lab.git(&fast, &["rev-parse", "--absolute-git-dir"]));
    let state_path = gitdir.join("aigit-work.json");
    let index_path = gitdir.join("aigit-index");
    let state_before = fs::read(&state_path).unwrap();
    let index_before = fs::read(&index_path).unwrap();
    lab.ok(&fast, &["status"]);
    assert_eq!(fs::read(&state_path).unwrap(), state_before);
    assert_eq!(fs::read(&index_path).unwrap(), index_before);

    lab.write(&fast, "f.txt", "second\n");
    lab.write(&full, "f.txt", "second\n");
    let (partial, mode) = publish_tree(&lab, &fast, &["f.txt".to_string()], "after status");
    let complete = full_publish_tree(&lab, &full, "after status full");
    assert_eq!(mode, "paths");
    assert_eq!(partial, complete);
}

#[test]
fn path_publish_falls_back_after_sync_scan() {
    let lab = Lab::new("paths-sync-scan");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first\n");
    full_publish_tree(&lab, &work, "first");
    lab.write(&work, "f.txt", "second\n");
    lab.ok(&work, &["sync"]);
    lab.write(&work, "f.txt", "third\n");
    let result = lab.ok(&work, &["publish", "--path", "f.txt"]);
    assert_eq!(result["snapshot"], "full");
    assert_eq!(published_file(&lab, &work, &result, "f.txt"), "third");
}

#[test]
fn path_publish_recovers_after_stopping_during_index_update() {
    for (label, args, failpoint) in [
        (
            "paths-interrupted",
            &["publish", "--path", "f.txt"][..],
            "publish_paths_index",
        ),
        (
            "paths-interrupted-full-scan",
            &["publish"][..],
            "publish_full_index",
        ),
    ] {
        let lab = Lab::new(label);
        let fast = lab.connect("fast");
        let full = lab.connect("full");
        for dir in [&fast, &full] {
            lab.write(dir, "f.txt", "first\n");
            lab.write(dir, "g.txt", "first\n");
            full_publish_tree(&lab, dir, "seed");
            lab.write(dir, "f.txt", "named change\n");
            lab.write(dir, "g.txt", "unlisted change\n");
        }
        let stopped = lab.run(&fast, args, &[("AIGIT_FAILPOINT", failpoint)], None);
        assert_eq!(stopped.code, 86, "{label}");
        let recovered = lab.ok(&fast, &["publish", "--path", "f.txt"]);
        let complete = full_publish_tree(&lab, &full, "complete");
        let commit = recovered["published"].as_str().unwrap();
        assert_eq!(recovered["snapshot"], "full", "{label}");
        assert_eq!(
            lab.git(&fast, &["show", "-s", "--format=%T", commit]),
            complete,
            "{label}"
        );
    }
}

#[test]
fn spread_skip_on_file_overlap_preserves_trusted_index() {
    let lab = Lab::new("paths-spread-skip-trust");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // w1 edits f.txt line 8 and publishes so its private index is trusted.
    lab.set_line(&w1, "f.txt", 8, "w1-first");
    let first = lab.ok(&w1, &["publish"]);
    assert_eq!(first["snapshot"], "full");

    // w2 lands a disjoint edit on the same file f.txt line 2.
    lab.set_line(&w2, "f.txt", 2, "w2-landed");
    let landed = lab.ok(&w2, &["land"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
    lab.settle();

    // `spread` skipped w1 because both touched f.txt, yet w1's trusted index
    // must remain intact so its next `publish --path` stays on the fast path.
    lab.set_line(&w1, "f.txt", 8, "w1-second");
    let next = lab.ok(&w1, &["publish", "--path", "f.txt"]);
    assert_eq!(next["snapshot"], "paths", "{next}");
    let commit = next["published"].as_str().unwrap();
    let content = lab.git(&w1, &["show", &format!("{commit}:f.txt")]);
    assert!(content.contains("w1-second"), "{content}");
}
