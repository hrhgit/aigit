//! Differential tests for `publish --path`: publishing named paths produces
//! the same tree as a full work-directory scan (docs/core/acceptance.md #79).
mod common;

use common::Lab;
use std::fs;
use std::path::Path;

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
fn seed_pair(lab: &Lab, fast: &Path, full: &Path, count: usize) {
    for dir in [fast, full] {
        lab.write(dir, ".gitignore", "ignored-dir/\nnested/\nignored-*.txt\n");
        for index in 0..count {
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
fn seed_next(state: &mut u64, count: usize) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state as usize) % count
}

#[cfg(unix)]
#[test]
fn path_publish_matches_full_scans_across_file_operations() {
    // Default tier runs one full cycle covering all 9 operation kinds;
    // AIGIT_TEST_LONG=1 runs the full 54-step / 64-file stress sweep.
    let (steps, count) = if common::expensive() {
        (54, 64)
    } else {
        (9, 10)
    };
    let lab = Lab::new("paths-differential");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    seed_pair(&lab, &fast, &full, count);
    let mut seed = 0x8f3c_7a25_d104_6be9;

    for step in 0..steps {
        let index = seed_next(&mut seed, count);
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
fn path_publish_treats_pathspecs_as_literal() {
    let lab = Lab::new("paths-literal");
    let fast = lab.connect("fast");
    let full = lab.connect("full");
    for dir in [&fast, &full] {
        lab.write(dir, "wild*.txt", "before\n");
        lab.write(dir, "wild-file.txt", "other\n");
        lab.write(dir, ":(glob)target.txt", "before magic\n");
        lab.write(dir, "target.txt", "glob target\n");
        full_publish_tree(&lab, dir, "seed");
    }
    // Edit both `wild*.txt` and `wild-file.txt` in `fast`, but pass only literal `wild*.txt`:
    // `wild-file.txt` must NOT be picked up as a glob match.
    lab.write(&fast, "wild*.txt", "after wild\n");
    lab.write(&fast, "wild-file.txt", "unlisted edit\n");
    lab.write(&full, "wild*.txt", "after wild\n");
    let (tree, mode) = publish_tree(&lab, &fast, &["wild*.txt".to_string()], "literal-wild");
    let expected = full_publish_tree(&lab, &full, "complete-wild");
    assert_eq!(tree, expected);
    assert_eq!(mode, "paths");

    // Also test pathspec magic prefix `:(glob)`.
    lab.write(&fast, ":(glob)target.txt", "after magic\n");
    lab.write(&full, ":(glob)target.txt", "after magic\n");
    let (tree, mode) = publish_tree(&lab, &fast, &[":(glob)target.txt".to_string()], "literal");
    let expected = full_publish_tree(&lab, &full, "complete");
    assert_eq!(tree, expected);
    assert_eq!(mode, "paths");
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
