//! Path resolution, outside-workdir rejection, symlinks, and non-UTF-8 paths
//! for `publish --path` (docs/core/acceptance.md #79, #81).
mod common;

#[cfg(unix)]
use common::AIGIT;
use common::Lab;
use std::fs;
use std::path::Path;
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
