use crate::common::{files_bin, find, list, repo};
use aigit_plugin_kit::fileclass::{CACHE, PRIVATE};
use serde_json::json;
use std::fs;
use std::path::Path;

#[test]
fn installs_only_status_and_aggregates_per_connected_directory() {
    let r = repo("alarm");
    let primary = &r.repo;
    r.init_aigit();
    let other = r.connect("other");
    let invalid = r.connect("invalid");
    let unattached = r.root.join("git-only");
    r.git(
        primary,
        &[
            "worktree",
            "add",
            "-qb",
            "git-only",
            unattached.to_str().unwrap(),
        ],
    );

    for dir in [primary.as_path(), &other, &unattached] {
        r.write(dir, PRIVATE, "*.key\n");
        r.write(dir, ".gitignore", "ignored.key\ntracked.key\n");
        r.write(dir, "ignored.key", "ignored");
        r.write(dir, "tracked.key", "tracked");
        r.write(dir, "loose.key", "loose");
        r.git(dir, &["add", "-f", "tracked.key"]);
    }
    fs::create_dir_all(invalid.join(PRIVATE)).unwrap();
    let out = list(&r, primary);
    assert_eq!(find(&out["exposed"], "tracked.key")["tracked"], true);
    assert_eq!(find(&out["exposed"], "loose.key")["tracked"], false);
    assert_eq!(out["exposed"].as_array().unwrap().len(), 2);
    assert_eq!(find(&out["items"], "ignored.key")["class"], "private");
    for dir in [primary.as_path(), other.as_path()] {
        for index in 0..7 {
            r.write(dir, &format!("extra{index}.key"), "secret");
        }
    }

    let status = r.aigit(primary, &["files", "status"]);
    assert_eq!(status["installed"], false);
    assert_eq!(status["alarms"].as_array().unwrap().len(), 3, "{status}");
    for (cmd, installed, changed) in [
        ("install", true, true),
        ("install", true, false),
        ("uninstall", false, true),
        ("uninstall", false, false),
        ("install", true, true),
    ] {
        assert_eq!(
            r.aigit(primary, &["files", cmd]),
            json!({"ok":true,"installed":installed,"changed":changed}),
        );
    }
    assert_eq!(
        r.git(primary, &["config", "--get-all", "aigit.status"]),
        "files"
    );
    for key in ["aigit.preLand", "aigit.onEvent"] {
        assert_eq!(r.git_try(primary, &["config", "--get-all", key]).code, 1);
    }
    let status = r.aigit(primary, &["files", "status"]);
    assert_eq!(status["installed"], true);
    let alarms = status["alarms"].as_array().unwrap();
    assert_eq!(alarms.len(), 3, "{status}");
    for dir in [primary.as_path(), other.as_path()] {
        let alarm = alarms
            .iter()
            .find(|a| a["dir"] == dir.to_str().unwrap())
            .unwrap();
        assert_eq!(alarm["kind"], "private_exposed");
        assert_eq!(alarm["total"], 9);
        assert_eq!(alarm["exposed"].as_array().unwrap().len(), 5);
        let text = alarm["text"].as_str().unwrap();
        assert!(
            text.contains(".gitignore")
                && text.contains("git rm --cached")
                && text.contains("历史"),
            "{text}"
        );
        assert!(alarm["since"].as_i64().unwrap() > 0);
    }
    let failed = alarms
        .iter()
        .find(|a| a["dir"] == invalid.to_str().unwrap())
        .unwrap();
    assert_eq!(failed["kind"], "files_check_failed");
    assert_eq!(failed["error"], "config");

    let aggregate = r.aigit(primary, &["status"]);
    let plugin = &aggregate["plugins"][0];
    assert_eq!(plugin["name"], "files", "{aggregate}");
    assert_eq!(plugin["alarm_count"], 3, "{aggregate}");
    assert_eq!(
        plugin["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|alarm| alarm["kind"] == "private_exposed")
            .count(),
        2,
        "{aggregate}"
    );
    r.aigit(primary, &["files", "uninstall"]);
    let aggregate = r.aigit(primary, &["status"]);
    assert_eq!(aggregate["plugins"], json!([]), "{aggregate}");
}

#[cfg(unix)]
#[test]
fn inaccessible_worktree_is_reported_alongside_healthy_ones() {
    use std::os::unix::fs::PermissionsExt;

    let r = repo("unreachable");
    let dir = &r.repo;
    r.init_aigit();
    let blocked = r.connect("blocked");
    r.write(dir, PRIVATE, "*.key\n");
    r.write(dir, "loose.key", "private");
    let original = fs::metadata(&blocked).unwrap().permissions();
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();
    let inaccessible = fs::read_dir(&blocked).is_err();
    let out = r.exec(files_bin(), dir, &["status", "--json"], &[], None);
    fs::set_permissions(&blocked, original).unwrap();
    if inaccessible {
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
        let alarms = out.json["alarms"].as_array().unwrap();
        assert_eq!(alarms.len(), 2, "{}", out.out);
        assert!(
            alarms
                .iter()
                .any(|a| a["dir"] == dir.to_str().unwrap() && a["kind"] == "private_exposed")
        );
        assert!(alarms.iter().any(|a| a["dir"] == blocked.to_str().unwrap()
            && a["kind"] == "files_check_failed"
            && a["error"] == "io"));
    }
}

#[test]
fn no_private_rules_never_scan_the_index() {
    let r = repo("no-scan");
    let dir = &r.repo;
    r.write(dir, CACHE, "*.cache\n");
    r.write(dir, ".git/index", "invalid index");
    let out = r.aigit(dir, &["files", "status"]);
    assert_eq!(out["alarms"], json!([]));

    r.write(dir, PRIVATE, "# 只有注释和反选\n \n\n!*.key\n");
    let out = r.aigit(dir, &["files", "status"]);
    assert_eq!(out["alarms"], json!([]));
    r.write(dir, PRIVATE, "*.key\n");
    let out = r.aigit(dir, &["files", "status"]);
    assert_eq!(out["alarms"][0]["kind"], "files_check_failed");
    assert_eq!(out["alarms"][0]["error"], "git");
}

#[cfg(unix)]
#[test]
fn unreadable_declaration_is_config_error() {
    use std::os::unix::fs::PermissionsExt;

    let r = repo("unreadable");
    let dir = &r.repo;
    r.write(dir, PRIVATE, "*.key\n");
    let path = dir.join(PRIVATE);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&path).is_ok() {
        // A privileged test runner can read even a mode-000 file.
        return;
    }
    let out = r.aigit_raw(dir, &["files"], &[], None);
    assert_ne!(out.code, 0);
    assert_eq!(out.json["error"], "config", "{}", out.out);
    let out = r.aigit(dir, &["files", "status"]);
    assert_eq!(out["alarms"][0]["error"], "config");
}

fn snapshot(root: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    fn visit(root: &Path, dir: &Path, files: &mut Vec<(std::path::PathBuf, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let rel = path.strip_prefix(root).unwrap().to_owned();
            if entry.file_type().unwrap().is_dir() {
                files.push((rel, Vec::new()));
                visit(root, &path, files);
            } else {
                files.push((rel, fs::read(path).unwrap()));
            }
        }
    }
    let mut files = Vec::new();
    visit(root, root, &mut files);
    files.sort_unstable();
    files
}

#[test]
fn listing_and_status_leave_repository_and_temporary_directory_unchanged() {
    let r = repo("readonly");
    let dir = &r.repo;
    r.init_aigit();
    r.aigit(dir, &["files", "install"]);
    r.write(dir, ".gitignore", "hidden/\n");
    r.write(dir, PRIVATE, "*.key\n");
    r.write(dir, "hidden/keep.key", "ignored");
    r.write(dir, "exposed.key", "visible");
    let tmp = r.root.join("command-tmp");
    fs::create_dir(&tmp).unwrap();
    let env = [
        ("TMPDIR", tmp.to_str().unwrap()),
        ("TMP", tmp.to_str().unwrap()),
        ("TEMP", tmp.to_str().unwrap()),
    ];
    let before = snapshot(dir);
    for args in [&["--json"][..], &["status", "--json"][..]] {
        let out = r.exec(files_bin(), dir, args, &env, None);
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
        assert_eq!(out.json["ok"], true);
        assert!(fs::read_dir(&tmp).unwrap().next().is_none());
        let after = snapshot(dir);
        assert_eq!(
            after.iter().map(|(path, _)| path).collect::<Vec<_>>(),
            before.iter().map(|(path, _)| path).collect::<Vec<_>>(),
            "repository entries changed after {args:?}"
        );
        for ((path, actual), (_, original)) in after.iter().zip(&before) {
            assert!(actual == original, "{path:?} changed after {args:?}");
        }
    }
}
