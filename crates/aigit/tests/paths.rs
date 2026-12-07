//! Publishing a known set of changed paths must produce the same tree as a
//! complete work-directory scan.
mod common;

#[cfg(unix)]
use common::AIGIT;
use common::Lab;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;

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

#[cfg(unix)]
fn seed_pair(lab: &Lab, fast: &Path, full: &Path) {
    for dir in [fast, full] {
        lab.write(dir, ".gitignore", "ignored-dir/\nnested/\nignored-*.txt\n");
        for index in 0..64 {
            lab.write(
                dir,
                &format!("deletes/file-{index}.txt"),
                &format!("delete {index}\n"),
            );
            lab.write(
                dir,
                &format!("renames/from-{index}.txt"),
                &format!("rename {index}\n"),
            );
            lab.write(
                dir,
                &format!("switchdir-{index}/child.txt"),
                &format!("directory {index}\n"),
            );
            lab.write(
                dir,
                &format!("switchfile-{index}"),
                &format!("file {index}\n"),
            );
            lab.write(
                dir,
                &format!("exec-{index}.sh"),
                &format!("#!/bin/sh\necho {index}\n"),
            );
        }
    }
    assert_eq!(
        full_publish_tree(lab, fast, "seed"),
        full_publish_tree(lab, full, "seed")
    );
}

#[cfg(unix)]
fn replace_symlink(path: &Path, target: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    if fs::symlink_metadata(path).is_ok() {
        fs::remove_file(path).unwrap();
    }
    std::os::unix::fs::symlink(target, path).unwrap();
}

#[cfg(unix)]
fn seed_next(state: &mut u64) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state as usize) % 64
}

#[cfg(unix)]
#[test]
fn path_publish_matches_full_scans_across_file_operations() {
    let lab = Lab::new("paths-differential");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    seed_pair(&lab, &fast, &full);
    let mut seed = 0x8f3c_7a25_d104_6be9;

    for step in 0..54 {
        let index = seed_next(&mut seed);
        let value = format!("step {step} value {index}\n");
        let (paths, absolute) = match step % 9 {
            0 => {
                let path = format!("ordinary/file-{index}.txt");
                lab.write(&fast, &path, &value);
                lab.write(&full, &path, &value);
                (vec![path], false)
            }
            1 => {
                let path = format!("deletes/file-{step}.txt");
                fs::remove_file(fast.join(&path)).unwrap();
                fs::remove_file(full.join(&path)).unwrap();
                (vec![path], false)
            }
            2 => {
                let from = format!("renames/from-{step}.txt");
                let to = format!("renames/to-{step}.txt");
                fs::rename(fast.join(&from), fast.join(&to)).unwrap();
                fs::rename(full.join(&from), full.join(&to)).unwrap();
                (vec![from, to], false)
            }
            3 => {
                let path = format!("switchdir-{step}");
                fs::remove_dir_all(fast.join(&path)).unwrap();
                fs::remove_dir_all(full.join(&path)).unwrap();
                lab.write(&fast, &path, &value);
                lab.write(&full, &path, &value);
                (vec![path], false)
            }
            4 => {
                let path = format!("switchfile-{step}");
                fs::remove_file(fast.join(&path)).unwrap();
                fs::remove_file(full.join(&path)).unwrap();
                let child = format!("{path}/child.txt");
                lab.write(&fast, &child, &value);
                lab.write(&full, &child, &value);
                (vec![path], false)
            }
            5 => {
                let path = format!("exec-{step}.sh");
                for dir in [&fast, &full] {
                    let file = dir.join(&path);
                    let mut permissions = fs::metadata(&file).unwrap().permissions();
                    use std::os::unix::fs::PermissionsExt;
                    permissions.set_mode(if step % 2 == 1 { 0o755 } else { 0o644 });
                    fs::set_permissions(file, permissions).unwrap();
                }
                (vec![path], false)
            }
            6 => {
                let path = format!("links/item-{step}");
                replace_symlink(&fast.join(&path), "../ordinary-target");
                replace_symlink(&full.join(&path), "../ordinary-target");
                (vec![path], false)
            }
            7 => {
                let path = format!("names/space line\nbreak *?[{step}].txt");
                lab.write(&fast, &path, &value);
                lab.write(&full, &path, &value);
                let absolute_path = fast.join(&path).display().to_string();
                if step % 2 == 1 {
                    (vec![absolute_path], true)
                } else {
                    (vec![path], false)
                }
            }
            _ => {
                let path = format!("ordinary/file-{index}.txt");
                lab.write(&fast, &path, &value);
                lab.write(&full, &path, &value);
                let ignored = format!("ignored-dir/file-{step}.txt");
                lab.write(&fast, &ignored, &value);
                lab.write(&full, &ignored, &value);
                let nested = fast.join("nested");
                let nested_full = full.join("nested");
                fs::create_dir_all(&nested).unwrap();
                fs::create_dir_all(&nested_full).unwrap();
                lab.git(&nested, &["init", "-q", "-b", "main"]);
                lab.git(&nested_full, &["init", "-q", "-b", "main"]);
                (
                    vec![
                        path,
                        ignored,
                        "absent/path.txt".to_string(),
                        "nested".to_string(),
                    ],
                    false,
                )
            }
        };

        let fast_tree = publish_tree(&lab, &fast, &paths, &format!("fast {step}"));
        let full_tree = full_publish_tree(&lab, &full, &format!("full {step}"));
        assert_eq!(
            fast_tree.0, full_tree,
            "different trees at step {step}, paths={paths:?}, absolute={absolute}"
        );
        let expected_mode = if step % 9 == 8 { "full" } else { "paths" };
        assert_eq!(
            fast_tree.1, expected_mode,
            "unexpected snapshot mode at step {step}, paths={paths:?}"
        );
    }
}

#[test]
fn path_publish_rejects_paths_outside_workdir() {
    let lab = Lab::new("paths-outside");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first version\n");
    full_publish_tree(&lab, &work, "first");
    lab.write(&work, "f.txt", "second version\n");
    let result = lab.run(&work, &["publish", "--path", "../outside.txt"], &[], None);
    assert_eq!(result.code, 1);
    assert_eq!(result.json["error"], "path");
    assert!(
        result.json["message"]
            .as_str()
            .unwrap()
            .contains("outside.txt")
    );
    let absolute = lab.root.join("absolute-outside.txt").display().to_string();
    let result = lab.run(&work, &["publish", "--path", &absolute], &[], None);
    assert_eq!(result.code, 1);
    assert_eq!(result.json["error"], "path");
    assert!(
        result.json["message"]
            .as_str()
            .unwrap()
            .contains("absolute-outside.txt")
    );
}

#[test]
fn path_publish_treats_pathspecs_as_literal() {
    let lab = Lab::new("paths-literal");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    lab.write(&fast, "wild*.txt", "before\n");
    lab.write(&full, "wild*.txt", "before\n");
    lab.write(&fast, "wild-file.txt", "other\n");
    lab.write(&full, "wild-file.txt", "other\n");
    lab.write(&fast, ":(glob)target.txt", "before magic\n");
    lab.write(&full, ":(glob)target.txt", "before magic\n");
    lab.write(&fast, "target.txt", "glob target\n");
    lab.write(&full, "target.txt", "glob target\n");
    full_publish_tree(&lab, &fast, "seed");
    full_publish_tree(&lab, &full, "seed");
    lab.write(&fast, ":(glob)target.txt", "after magic\n");
    lab.write(&full, ":(glob)target.txt", "after magic\n");
    let (tree, mode) = publish_tree(&lab, &fast, &[":(glob)target.txt".to_string()], "literal");
    let expected = full_publish_tree(&lab, &full, "complete");
    assert_eq!(tree, expected);
    assert_eq!(mode, "paths");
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
}

#[test]
fn path_publish_falls_back_when_recorded_head_changes() {
    let lab = Lab::new("paths-head-changed");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first\n");
    full_publish_tree(&lab, &work, "first");
    lab.git(&work, &["commit", "--allow-empty", "-q", "-m", "move head"]);
    lab.write(&work, "f.txt", "second\n");
    let result = lab.ok(&work, &["publish", "--path", "f.txt"]);
    assert_eq!(result["snapshot"], "full");
}

#[test]
fn path_publish_falls_back_when_recorded_base_changes() {
    let lab = Lab::new("paths-base-changed");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "committed change\n");
    lab.git(&work, &["add", "-A"]);
    lab.git(&work, &["commit", "-q", "-m", "work commit"]);
    full_publish_tree(&lab, &work, "first");
    let head = lab.git(&work, &["rev-parse", "HEAD"]);
    lab.git(&work, &["update-ref", "refs/aigit/main", &head]);
    let result = lab.ok(&work, &["publish", "--path", "f.txt"]);
    assert_eq!(result["snapshot"], "full");
}

#[test]
fn first_path_publish_uses_a_full_scan() {
    let lab = Lab::new("paths-first");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first version\n");
    let result = lab.ok(&work, &["publish", "--path", "f.txt"]);
    assert_eq!(result["snapshot"], "full");
}

#[test]
fn path_publish_uses_the_index_saved_by_a_full_publish() {
    let lab = Lab::new("paths-saved-index");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first version\n");
    full_publish_tree(&lab, &work, "first");
    lab.write(&work, "f.txt", "second version\n");
    let result = lab.ok(&work, &["publish", "--path", "f.txt"]);
    assert_eq!(result["snapshot"], "paths");
}

#[test]
fn path_publish_falls_back_when_recorded_tree_differs() {
    let lab = Lab::new("paths-tree-changed");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first version\n");
    full_publish_tree(&lab, &work, "first");
    let gitdir = PathBuf::from(lab.git(&work, &["rev-parse", "--absolute-git-dir"]));
    let state_path = gitdir.join("aigit-work.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["index_tree"] = serde_json::json!("not-the-recorded-tree");
    fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    lab.write(&work, "f.txt", "second version\n");
    let result = lab.ok(&work, &["publish", "--path", "f.txt"]);
    assert_eq!(result["snapshot"], "full");
}

#[test]
fn path_publish_falls_back_when_saved_change_is_missing() {
    let lab = Lab::new("paths-no-change");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first\n");
    full_publish_tree(&lab, &work, "first");
    let gitdir = PathBuf::from(lab.git(&work, &["rev-parse", "--absolute-git-dir"]));
    let state_path = gitdir.join("aigit-work.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["change"] = serde_json::Value::Null;
    fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    // Nor does the center know the directory for one: without its id it is
    // another directory of the same name.
    fs::remove_file(gitdir.join("aigit-dir-id")).unwrap();
    lab.write(&work, "f.txt", "second\n");
    let result = lab.run(
        &work,
        &["publish", "--path", "f.txt"],
        &[("AIGIT_FAILPOINT", "publish_paths_index")],
        None,
    );
    // The version noted is of no change the center knows of under the new
    // id: the files are recorded as that new change, read in full.
    assert_eq!(result.code, 0, "{} {}", result.out, result.err);
    assert_eq!(result.json["snapshot"], "full");
}

#[test]
fn path_publish_falls_back_when_saved_version_is_missing() {
    let lab = Lab::new("paths-no-version");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first\n");
    full_publish_tree(&lab, &work, "first");
    let gitdir = PathBuf::from(lab.git(&work, &["rev-parse", "--absolute-git-dir"]));
    let state_path = gitdir.join("aigit-work.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["last_version"] = serde_json::Value::Null;
    fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    lab.write(&work, "f.txt", "second\n");
    let result = lab.ok(&work, &["publish", "--path", "f.txt"]);
    assert_eq!(result["snapshot"], "full");
}

#[test]
fn path_publish_falls_back_when_saved_base_differs() {
    let lab = Lab::new("paths-saved-base-differs");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first\n");
    full_publish_tree(&lab, &work, "first");
    let gitdir = PathBuf::from(lab.git(&work, &["rev-parse", "--absolute-git-dir"]));
    let state_path = gitdir.join("aigit-work.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["last_base"] = serde_json::json!("different-base");
    fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    lab.write(&work, "f.txt", "second\n");
    let result = lab.ok(&work, &["publish", "--path", "f.txt"]);
    assert_eq!(result["snapshot"], "full");
}

#[test]
fn path_publish_falls_back_when_saved_index_base_differs() {
    let lab = Lab::new("paths-index-base-differs");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first\n");
    full_publish_tree(&lab, &work, "first");
    let gitdir = PathBuf::from(lab.git(&work, &["rev-parse", "--absolute-git-dir"]));
    let state_path = gitdir.join("aigit-work.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["index_base"] = serde_json::json!("different-base");
    fs::write(&state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    lab.write(&work, "f.txt", "second\n");
    let result = lab.ok(&work, &["publish", "--path", "f.txt"]);
    assert_eq!(result["snapshot"], "full");
}

#[test]
fn path_publish_falls_back_for_a_missing_path_that_is_not_in_the_index() {
    let lab = Lab::new("paths-missing");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "first version\n");
    full_publish_tree(&lab, &work, "first");
    lab.write(&work, "f.txt", "second version\n");
    let result = lab.ok(
        &work,
        &["publish", "--path", "f.txt", "--path", "absent.txt"],
    );
    assert_eq!(result["snapshot"], "full");
}

#[test]
fn path_publish_of_a_missing_unindexed_path_is_a_noop() {
    let lab = Lab::new("paths-missing-noop");
    let work = lab.connect("work");
    lab.write(&work, "f.txt", "seed\n");
    full_publish_tree(&lab, &work, "seed");
    let result = lab.ok(&work, &["publish", "--path", "absent.txt"]);
    assert_eq!(result["snapshot"], "full");
    assert!(result["published"].is_null());
}

#[test]
fn path_publish_with_only_ignored_paths_is_a_noop() {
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
}

#[test]
fn path_publish_matches_full_scan_for_a_force_added_ignored_file() {
    let lab = Lab::new("paths-force-added-ignored");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, ".gitignore", "ignored.txt\n");
        lab.write(dir, "ignored.txt", "before first version\n");
        lab.git(dir, &["add", "-f", "ignored.txt"]);
        full_publish_tree(&lab, dir, "seed");
        lab.write(dir, "ignored.txt", "after first version\n");
    }
    let (partial, mode) = publish_tree(
        &lab,
        &fast,
        &["ignored.txt".to_string()],
        "force-added ignored",
    );
    let complete = full_publish_tree(&lab, &full, "force-added ignored full");
    assert_eq!(mode, "paths");
    assert_eq!(partial, complete);
}

#[test]
fn path_publish_of_the_workdir_root_matches_a_full_scan() {
    let lab = Lab::new("paths-root");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, "f.txt", "first\n");
        full_publish_tree(&lab, dir, "seed");
        lab.write(dir, "f.txt", "second\n");
    }
    let (partial, mode) = publish_tree(&lab, &fast, &[".".to_string()], "root");
    let complete = full_publish_tree(&lab, &full, "full");
    assert_eq!(mode, "paths");
    assert_eq!(partial, complete);
}

#[test]
fn path_publish_falls_back_when_gitignore_changes() {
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
}

#[test]
fn path_publish_falls_back_when_gitattributes_changes() {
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
fn path_publish_handles_a_nested_repository_like_a_full_scan() {
    let lab = Lab::new("paths-nested-repository");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, "seed.txt", "seed\n");
        full_publish_tree(&lab, dir, "seed");
        let nested = dir.join("nested");
        fs::create_dir_all(&nested).unwrap();
        lab.git(&nested, &["init", "-q", "-b", "main"]);
        lab.write(&nested, "inner.txt", "nested content\n");
        lab.git(&nested, &["add", "-A"]);
        lab.git(&nested, &["commit", "-q", "-m", "nested"]);
    }
    let partial = lab.run(&fast, &["publish", "--path", "nested"], &[], None);
    let complete = lab.run(&full, &["publish"], &[], None);
    assert_eq!(partial.code, 1);
    assert_eq!(complete.code, 1);
    assert_eq!(partial.json["error"], "submodule");
    assert_eq!(partial.json["error"], complete.json["error"]);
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
fn path_publish_resolves_relative_paths_from_the_invocation_directory() {
    let lab = Lab::new("paths-invocation-directory");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, "root.txt", "root before\n");
        lab.write(dir, "sub/relative.txt", "relative before\n");
        lab.write(dir, "sub/absolute.txt", "absolute before\n");
        full_publish_tree(&lab, dir, "seed");
    }

    for (path, filename, content) in [
        ("relative.txt", "sub/relative.txt", "relative after\n"),
        ("../root.txt", "root.txt", "parent after\n"),
    ] {
        lab.write(&fast, filename, content);
        lab.write(&full, filename, content);
        let result = lab.ok(&fast, &["-C", "sub", "publish", "--path", path]);
        let commit = result["published"].as_str().unwrap();
        let partial = lab.git(&fast, &["show", "-s", "--format=%T", commit]);
        let complete = full_publish_tree(&lab, &full, "relative full");
        assert_eq!(result["snapshot"], "paths");
        assert_eq!(partial, complete);
    }

    lab.write(&fast, "sub/absolute.txt", "absolute after\n");
    lab.write(&full, "sub/absolute.txt", "absolute after\n");
    let absolute = fast.join("sub/absolute.txt").display().to_string();
    let result = lab.ok(&fast, &["-C", "sub", "publish", "--path", &absolute]);
    let commit = result["published"].as_str().unwrap();
    let partial = lab.git(&fast, &["show", "-s", "--format=%T", commit]);
    let complete = full_publish_tree(&lab, &full, "absolute full");
    assert_eq!(result["snapshot"], "paths");
    assert_eq!(partial, complete);
}

// A path named through a link to the work directory (as a hook of an agent
// may name it) is inside it: by where it really is, not by how it is spelled.
#[cfg(unix)]
#[test]
fn path_publish_takes_a_path_named_through_a_link() {
    let lab = Lab::new("paths-link");
    let dir = lab.connect("a");
    lab.write(&dir, "sub/f.txt", "one\n");
    publish_tree(&lab, &dir, &[], "first");
    let link = lab.root.join("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();

    lab.write(&dir, "sub/f.txt", "two\n");
    let named = link.join("sub/f.txt").display().to_string();
    let (tree, how) = publish_tree(&lab, &dir, &[named], "by its full name");
    assert_eq!(how, "paths");
    assert_eq!(
        lab.git(&dir, &["show", &format!("{tree}:sub/f.txt")]),
        "two"
    );

    // Run from a directory reached through the link, with a relative name.
    lab.write(&dir, "sub/f.txt", "three\n");
    let there = link.join("sub").display().to_string();
    let args = ["-C", &there, "publish", "--path", "f.txt"];
    let from_there = lab.run(&lab.root, &args, &[], None);
    assert_eq!(from_there.json["snapshot"], "paths", "{}", from_there.out);
    let commit = from_there.json["published"].as_str().unwrap();
    assert_eq!(
        lab.git(&dir, &["show", &format!("{commit}:sub/f.txt")]),
        "three"
    );

    // The link itself names the whole directory.
    lab.write(&dir, "g.txt", "new\n");
    let whole = link.display().to_string();
    let (tree, how) = publish_tree(&lab, &dir, &[whole], "all of it");
    assert_eq!(how, "paths");
    assert_eq!(lab.git(&dir, &["show", &format!("{tree}:g.txt")]), "new");

    // What is elsewhere stays refused, however it is named.
    let away = lab.root.join("away");
    fs::create_dir_all(&away).unwrap();
    std::os::unix::fs::symlink(&away, lab.root.join("elsewhere")).unwrap();
    let named = lab.root.join("elsewhere/x.txt").display().to_string();
    let refused = lab.run(&dir, &["publish", "--path", &named], &[], None);
    assert_eq!(refused.json["error"], "path", "{}", refused.out);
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
}

#[test]
fn omitted_changes_enter_on_the_next_full_publish() {
    let lab = Lab::new("paths-omitted");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, "f.txt", "first\n");
        lab.write(dir, "g.txt", "before\n");
        full_publish_tree(&lab, dir, "first");
    }
    lab.write(&fast, "f.txt", "named change\n");
    lab.write(&fast, "g.txt", "omitted change\n");
    lab.write(&full, "f.txt", "named change\n");
    let (partial, mode) = publish_tree(&lab, &fast, &["f.txt".to_string()], "partial");
    let expected_partial = full_publish_tree(&lab, &full, "partial twin");
    assert_eq!(mode, "paths");
    assert_eq!(partial, expected_partial);
    let result = lab.ok(&fast, &["publish"]);
    assert_eq!(result["snapshot"], "full");
    let commit = result["published"].as_str().unwrap();
    assert_eq!(
        lab.git(&fast, &["show", &format!("{commit}:g.txt")]),
        "omitted change"
    );
}

#[test]
fn path_publish_recovers_after_stopping_during_index_update() {
    let lab = Lab::new("paths-interrupted");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, "f.txt", "first\n");
        full_publish_tree(&lab, dir, "first");
        lab.write(dir, "f.txt", "named change\n");
        lab.write(dir, "g.txt", "unlisted change\n");
    }
    let stopped = lab.run(
        &fast,
        &["publish", "--path", "f.txt"],
        &[("AIGIT_FAILPOINT", "publish_paths_index")],
        None,
    );
    assert_eq!(stopped.code, 86);
    let recovered = lab.ok(&fast, &["publish", "--path", "f.txt"]);
    let complete = full_publish_tree(&lab, &full, "complete");
    let commit = recovered["published"].as_str().unwrap();
    assert_eq!(recovered["snapshot"], "full");
    assert_eq!(
        lab.git(&fast, &["show", "-s", "--format=%T", commit]),
        complete
    );
}

#[test]
fn path_publish_recovers_after_stopping_during_full_index_update() {
    let lab = Lab::new("paths-interrupted-full-scan");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, "f.txt", "first\n");
        lab.write(dir, "g.txt", "first\n");
        full_publish_tree(&lab, dir, "seed");
        lab.write(dir, "f.txt", "named change\n");
        lab.write(dir, "g.txt", "unlisted change\n");
    }
    let stopped = lab.run(
        &fast,
        &["publish"],
        &[("AIGIT_FAILPOINT", "publish_full_index")],
        None,
    );
    assert_eq!(stopped.code, 86);
    let recovered = lab.ok(&fast, &["publish", "--path", "f.txt"]);
    let complete = full_publish_tree(&lab, &full, "complete");
    let commit = recovered["published"].as_str().unwrap();
    assert_eq!(recovered["snapshot"], "full");
    assert_eq!(
        lab.git(&fast, &["show", "-s", "--format=%T", commit]),
        complete
    );
}

#[cfg(unix)]
#[test]
fn path_publish_accepts_an_untouched_non_utf8_tracked_path() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let lab = Lab::empty("paths-non-utf8-tracked");
    let repo = lab.repo();
    fs::create_dir_all(&repo).unwrap();
    lab.git(&repo, &["init", "-q", "-b", "main"]);
    lab.write(&repo, "f.txt", "base\n");
    let bad = OsString::from_vec(vec![b'b', b'a', b'd', 0xff, b'.', b't']);
    fs::write(repo.join(&bad), b"unchanged baseline content\n").unwrap();
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "initial"]);
    lab.ok(&repo, &["init"]);
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, "f.txt", "first version\n");
    }
    let fast_tree = full_publish_tree(&lab, &fast, "first version");
    let full_tree = full_publish_tree(&lab, &full, "first version");
    assert_eq!(fast_tree, full_tree);

    let mut command = Command::new(AIGIT);
    command
        .current_dir(&fast)
        .env("PATH", common::test_path([lab.root.join("bin")]))
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["--json", "publish", "--path"])
        .arg(bad);
    let out = command.output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let partial: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let complete = lab.ok(&full, &["publish"]);
    assert_eq!(partial["snapshot"], "paths");
    assert!(partial["published"].is_null());
    assert_eq!(complete["snapshot"], "full");
    assert!(complete["published"].is_null());
    assert_eq!(fast_tree, full_tree);
}

#[cfg(unix)]
#[test]
fn path_publish_transmits_non_utf8_path_bytes_and_matches_full_scan_error() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let lab = Lab::new("paths-non-utf8");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, "seed.txt", "seed\n");
        full_publish_tree(&lab, dir, "seed");
        let name = OsString::from_vec(vec![b'b', b'a', b'd', 0xff, b'.', b't']);
        fs::write(dir.join(name), b"content\n").unwrap();
    }
    let path = OsString::from_vec(vec![b'b', b'a', b'd', 0xff, b'.', b't']);
    let mut command = Command::new(AIGIT);
    command
        .current_dir(&fast)
        .env("PATH", common::test_path([lab.root.join("bin")]))
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["--json", "publish", "--path"])
        .arg(path);
    let fast = command.output().unwrap();
    assert_eq!(fast.status.code(), Some(1));
    let fast_json: serde_json::Value = serde_json::from_slice(&fast.stdout).unwrap();
    let full = lab.run(&full, &["publish"], &[], None);
    assert_eq!(full.code, 1);
    assert_eq!(fast_json["error"], full.json["error"]);
    assert_eq!(fast_json["error"], "path");
    assert_eq!(fast_json["message"], full.json["message"]);
}
