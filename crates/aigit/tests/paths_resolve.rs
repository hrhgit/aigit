//! Path resolution, outside-workdir rejection, symlinks, and non-UTF-8 paths
//! for `publish --path` (docs/core/acceptance/README.md #79, #81).

use crate::common::{Lab, aigit_bin};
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

#[test]
fn path_publish_checks_git_directories_relative_to_the_checkout() {
    let lab = Lab::new("paths-under-outer-git");
    let work = lab.connect("outer/.git/scratch/checkout");
    lab.write(&work, "f.txt", "seed\n");
    full_publish_tree(&lab, &work, "seed");
    lab.write(&work, "f.txt", "updated\n");
    lab.write(&work, "unlisted.txt", "unlisted\n");

    let absolute = work.join("f.txt").display().to_string();
    let (commit, mode) = publish_tree(&lab, &work, &[absolute], "absolute");
    assert_eq!(mode, "paths");
    assert_eq!(
        lab.git(&work, &["show", &format!("{commit}:f.txt")]),
        "updated"
    );
    assert_eq!(lab.git(&work, &["ls-tree", &commit, "unlisted.txt"]), "");

    fs::create_dir_all(work.join("nested/.git")).unwrap();
    for path in [".git/config", "nested/.git/../../f.txt", "missing/../f.txt"] {
        let named = work.join(path);
        let result = lab.run(
            &work,
            &["publish", "--path", named.to_str().unwrap()],
            &[],
            None,
        );
        assert_eq!(result.json["error"], "path", "{path}: {}", result.out);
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

#[cfg(all(unix, not(target_os = "macos")))]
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

    let mut command = lab.command(aigit_bin(), &fast);
    command.args(["--json", "publish", "--path"]).arg(bad);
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
}

#[cfg(all(unix, not(target_os = "macos")))]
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
    let mut command = lab.command(aigit_bin(), &fast);
    command.args(["--json", "publish", "--path"]).arg(path);
    let fast = command.output().unwrap();
    assert_eq!(fast.status.code(), Some(1));
    let fast_json: serde_json::Value = serde_json::from_slice(&fast.stdout).unwrap();
    let full = lab.run(&full, &["publish"], &[], None);
    assert_eq!(full.code, 1);
    assert_eq!(fast_json["error"], full.json["error"]);
    assert_eq!(fast_json["error"], "path");
    assert_eq!(fast_json["message"], full.json["message"]);
}

// #9-4: 工作目录内的目录软链：指向外部的拒绝（含经 `..` 穿越），指向内部的解析到真实目录走快路径，
// 软链自身仍按软链记入索引，坏软链下的子路径拒绝。
#[cfg(unix)]
#[test]
fn path_publish_handles_symlinks_inside_workdir() {
    let lab = Lab::new("paths-inner-symlink");
    let dir = lab.connect("a");
    let outside = lab.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "secret\n").unwrap();
    fs::write(lab.root.join("escape.txt"), "escape\n").unwrap();
    fs::create_dir_all(dir.join("real")).unwrap();
    lab.write(&dir, "real/in.txt", "one\n");
    std::os::unix::fs::symlink(&outside, dir.join("out_link")).unwrap();
    std::os::unix::fs::symlink(dir.join("real"), dir.join("in_link")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret.txt"), dir.join("file_link")).unwrap();
    std::os::unix::fs::symlink(lab.root.join("no_such_target"), dir.join("bad_link")).unwrap();
    publish_tree(&lab, &dir, &[], "seed");

    // 1. Path traversing an in-workdir symlink to outside must be rejected, not fall back to full scan.
    let res = lab.run(
        &dir,
        &["publish", "--path", "out_link/secret.txt"],
        &[],
        None,
    );
    assert_eq!(
        res.code, 1,
        "must reject outside symlink target: {}",
        res.out
    );
    assert_eq!(res.json["error"], "path", "{}", res.out);

    // 2. `..` traversing an in-workdir symlink must resolve via real filesystem, not lexically collapse.
    let res = lab.run(
        &dir,
        &["publish", "--path", "out_link/../escape.txt"],
        &[],
        None,
    );
    assert_eq!(
        res.code, 1,
        "must not lexically collapse out_link/..: {}",
        res.out
    );
    assert_eq!(res.json["error"], "path", "{}", res.out);

    // 3. Path under a dangling symlink must be rejected.
    let res = lab.run(
        &dir,
        &["publish", "--path", "bad_link/child.txt"],
        &[],
        None,
    );
    assert_eq!(
        res.code, 1,
        "must reject path under dangling symlink: {}",
        res.out
    );
    assert_eq!(res.json["error"], "path", "{}", res.out);

    // 4. Path traversing an in-workdir symlink to another dir inside workdir takes fast path.
    lab.write(&dir, "real/in.txt", "two\n");
    let (tree, how) = publish_tree(&lab, &dir, &["in_link/in.txt".into()], "via inner link");
    assert_eq!(how, "paths");
    assert_eq!(
        lab.git(&dir, &["show", &format!("{tree}:real/in.txt")]),
        "two"
    );

    // 5. Naming a symlink itself (even one pointing outside or dangling) records the symlink on fast path.
    fs::remove_file(dir.join("file_link")).unwrap();
    std::os::unix::fs::symlink(outside.join("other.txt"), dir.join("file_link")).unwrap();
    let (tree, how) = publish_tree(&lab, &dir, &["file_link".into()], "updated symlink");
    assert_eq!(how, "paths");
    assert_eq!(
        lab.git(&dir, &["show", &format!("{tree}:file_link")]),
        outside.join("other.txt").to_string_lossy()
    );

    fs::remove_file(dir.join("bad_link")).unwrap();
    std::os::unix::fs::symlink(lab.root.join("other_missing"), dir.join("bad_link")).unwrap();
    let (tree, how) = publish_tree(&lab, &dir, &["bad_link".into()], "updated dangling");
    assert_eq!(how, "paths");
    assert_eq!(
        lab.git(&dir, &["show", &format!("{tree}:bad_link")]),
        lab.root.join("other_missing").to_string_lossy()
    );
}

// #16: 指向工作目录内部子目录或文件的外部符号链接，作为 `-C` 工作目录或 `--path` 传入时
// 都应按其真实位置归入工作目录并走快路径。
#[cfg(unix)]
#[test]
fn path_publish_accepts_external_symlink_pointing_to_subdir_or_file_inside_workdir() {
    let lab = Lab::new("paths-ext-subdir-link");
    let dir = lab.connect("a");
    lab.write(&dir, "sub/f.txt", "one\n");
    publish_tree(&lab, &dir, &[], "seed");

    let sub_link = lab.root.join("sub_link");
    std::os::unix::fs::symlink(dir.join("sub"), &sub_link).unwrap();
    let file_link = lab.root.join("file_link");
    std::os::unix::fs::symlink(dir.join("sub/f.txt"), &file_link).unwrap();

    // 1. `-C sub_link publish --path .`
    lab.write(&dir, "sub/f.txt", "two\n");
    let sub_link_str = sub_link.display().to_string();
    let res = lab.run(
        &lab.root,
        &["-C", &sub_link_str, "publish", "--path", "."],
        &[],
        None,
    );
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(res.json["snapshot"], "paths", "{}", res.out);
    let commit = res.json["published"].as_str().unwrap();
    assert_eq!(
        lab.git(&dir, &["show", &format!("{commit}:sub/f.txt")]),
        "two"
    );

    // 2. `--path /.../sub_link` from the workdir root
    lab.write(&dir, "sub/f.txt", "three\n");
    let (tree, how) = publish_tree(&lab, &dir, &[sub_link_str], "via ext sub_link");
    assert_eq!(how, "paths");
    assert_eq!(
        lab.git(&dir, &["show", &format!("{tree}:sub/f.txt")]),
        "three"
    );

    // 3. `--path /.../file_link` pointing to a file inside the workdir
    lab.write(&dir, "sub/f.txt", "four\n");
    let (tree, how) = publish_tree(
        &lab,
        &dir,
        &[file_link.display().to_string()],
        "via ext file_link",
    );
    assert_eq!(how, "paths");
    assert_eq!(
        lab.git(&dir, &["show", &format!("{tree}:sub/f.txt")]),
        "four"
    );
}

// S3: `-C <工作目录内目录软链> publish --path .` 与显式目录穿越 `--path <软链>/`、`/.`
// 必须按目录语义解析：内部目录软链解析到目标目录并发布改动；外部软链、断链与文件尾斜杠一律报 `path`。
#[cfg(unix)]
#[test]
fn path_publish_follows_directory_traversal_on_internal_symlinks_and_rejects_outside() {
    let lab = Lab::new("paths-dir-traverse-symlinks");
    let dir = lab.connect("a");
    let outside = lab.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "secret\n").unwrap();
    lab.write(&dir, "real/a.txt", "one\n");
    lab.write(&dir, "gone_dir/x.txt", "gone\n");
    std::os::unix::fs::symlink(dir.join("real"), dir.join("in_link")).unwrap();
    std::os::unix::fs::symlink(".", dir.join("self_link")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("out_link")).unwrap();
    std::os::unix::fs::symlink(lab.root.join("no_such"), dir.join("bad_link")).unwrap();
    publish_tree(&lab, &dir, &[], "seed");

    // 1. `-C w/in_link publish --path .` must publish edits inside `real/`.
    lab.write(&dir, "real/a.txt", "two\n");
    lab.write(&dir, "real/b.txt", "added\n");
    let in_link = dir.join("in_link").display().to_string();
    let res = lab.run(
        &lab.root,
        &["-C", &in_link, "publish", "--path", "."],
        &[],
        None,
    );
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(res.json["snapshot"], "paths", "{}", res.out);
    let commit = res.json["published"].as_str().expect("must publish real/");
    assert_eq!(
        lab.git(&dir, &["show", &format!("{commit}:real/a.txt")]),
        "two"
    );
    assert_eq!(
        lab.git(&dir, &["show", &format!("{commit}:real/b.txt")]),
        "added"
    );

    // 2. `-C w/self_link publish --path .` must publish edits across the worktree.
    lab.write(&dir, "top.txt", "top-edit\n");
    let self_link = dir.join("self_link").display().to_string();
    let res = lab.run(
        &lab.root,
        &["-C", &self_link, "publish", "--path", "."],
        &[],
        None,
    );
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(res.json["snapshot"], "paths", "{}", res.out);
    let commit = res.json["published"].as_str().expect("must publish root");
    assert_eq!(
        lab.git(&dir, &["show", &format!("{commit}:top.txt")]),
        "top-edit"
    );

    // 3. Explicit trailing `/` and `/.` on `in_link` resolve to `real/`.
    for (spec, content) in [("in_link/", "three\n"), ("in_link/.", "four\n")] {
        lab.write(&dir, "real/a.txt", content);
        let (tree, how) = publish_tree(&lab, &dir, &[spec.to_string()], spec);
        assert_eq!(how, "paths", "{spec}");
        assert_eq!(
            lab.git(&dir, &["show", &format!("{tree}:real/a.txt")]),
            content.trim_end(),
            "{spec}"
        );
    }

    // 4. Trailing `/` or `/.` on outside symlink, dangling symlink, or regular file is rejected.
    for bad in [
        "out_link/",
        "out_link/.",
        "bad_link/",
        "bad_link/.",
        "real/a.txt/",
    ] {
        let res = lab.run(&dir, &["publish", "--path", bad], &[], None);
        assert_eq!(res.code, 1, "must reject {bad}: {}", res.out);
        assert_eq!(res.json["error"], "path", "{bad}: {}", res.out);
    }

    // 5. Trailing `/` on a deleted directory still records the deletion on fast path.
    fs::remove_dir_all(dir.join("gone_dir")).unwrap();
    let (tree, how) = publish_tree(&lab, &dir, &["gone_dir/".to_string()], "rm dir");
    assert_eq!(how, "paths");
    let listed = lab.git(&dir, &["ls-tree", "-r", "--name-only", &tree]);
    assert!(!listed.lines().any(|p| p == "gone_dir/x.txt"), "{listed}");
}

// L4: `.git` 及其内部路径（含经外部软链指向 `.git/*`）一律报 `path` 拒绝，
// 不空操作也不因 git add 失败而静默回退全扫带入未声明改动。
#[test]
fn path_publish_rejects_dot_git_paths_and_external_symlinks_into_dot_git() {
    let lab = Lab::new("paths-dot-git");
    let repo = lab.repo();
    lab.write(&repo, "f.txt", "one\n");
    publish_tree(&lab, &repo, &[], "seed");
    lab.write(&repo, "unlisted.txt", "must not publish\n");

    for bad in [".git", ".git/config", ".git/nonexistent", ".GIT/config"] {
        let res = lab.run(&repo, &["publish", "--path", bad], &[], None);
        assert_eq!(res.code, 1, "must reject {bad}: {}", res.out);
        assert_eq!(res.json["error"], "path", "{bad}: {}", res.out);
    }

    #[cfg(unix)]
    {
        let cfg_link = lab.root.join("ext_git_config");
        std::os::unix::fs::symlink(repo.join(".git/config"), &cfg_link).unwrap();
        let res = lab.run(
            &repo,
            &["publish", "--path", &cfg_link.display().to_string()],
            &[],
            None,
        );
        assert_eq!(
            res.code, 1,
            "must reject ext link to .git/config: {}",
            res.out
        );
        assert_eq!(res.json["error"], "path", "{}", res.out);

        let dir_link = lab.root.join("ext_git_dir");
        std::os::unix::fs::symlink(repo.join(".git"), &dir_link).unwrap();
        let res = lab.run(
            &repo,
            &[
                "publish",
                "--path",
                &dir_link.join("nonexistent").display().to_string(),
            ],
            &[],
            None,
        );
        assert_eq!(
            res.code, 1,
            "must reject ext link to .git/nonexistent: {}",
            res.out
        );
        assert_eq!(res.json["error"], "path", "{}", res.out);
    }
}

#[test]
fn path_publish_uses_only_the_explicit_test_identity() {
    let lab = Lab::new("paths-env-isolation");
    let dir = lab.connect("work");
    lab.write(&dir, "f.txt", "first version\n");
    full_publish_tree(&lab, &dir, "first");

    // Even when the outer test runner sets AIGIT_AGENT, lab.command strips it
    // so publishing an untouched path does not re-record a version.
    let out = lab
        .command(aigit_bin(), &dir)
        .args(["--json", "publish", "--path", "f.txt"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let dup: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(dup["snapshot"], "paths", "{dup}");
    assert!(dup["published"].is_null(), "{dup}");

    // Explicitly passing AIGIT_AGENT still records the caller's agent identity.
    let explicit = lab.run(
        &dir,
        &["publish", "--path", "f.txt"],
        &[("AIGIT_AGENT", "codex/explicit-paths")],
        None,
    );
    assert_eq!(explicit.code, 0, "{} {}", explicit.out, explicit.err);
    assert_eq!(explicit.json["snapshot"], "paths", "{}", explicit.out);
    assert!(
        explicit.json["published"].is_string(),
        "explicit AIGIT_AGENT must record a version: {}",
        explicit.out
    );
    assert_eq!(
        explicit.json["status"]["version"]["who"]["agent"],
        "codex/explicit-paths"
    );
}
