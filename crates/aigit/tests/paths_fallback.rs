//! Trust-invalidation fallbacks and crash recovery for `publish --path`
//! (docs/core/acceptance.md #79, #80).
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
    state["change"] = Value::Null;
    fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    // Without its id it is treated as another directory of the same name.
    fs::remove_file(gitdir.join("aigit-dir-id")).unwrap();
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
