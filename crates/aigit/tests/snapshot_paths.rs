//! Unified snapshot and strict path resolution rules (W14 #1–#4):
//! - newly ignored files are dropped across full, directory `--path`, single-file `--path`, and `followCommand` named snapshots;
//! - `--path` pointing to an entire ignored directory is rejected without falling back to full scan;
//! - non-directory intermediate segments, lexical `..` over missing segments, and `.git` traversal are rejected;
//! - mid-snapshot worktree disappearance reports `worktree_missing` and leaves `aigit-index` untouched via atomic temp rename.

#[cfg(unix)]
use crate::common;
use crate::common::Lab;
use std::fs;
use std::path::{Path, PathBuf};

fn tree_files(lab: &Lab, dir: &Path, commit: &str) -> Vec<String> {
    lab.git(dir, &["ls-tree", "-r", "--name-only", commit])
        .lines()
        .map(str::to_string)
        .collect()
}

/// W14 #1: a file previously cached in `aigit-index` that becomes ignored is
/// dropped even by single-file `publish --path <file>` without leaking edits.
#[test]
fn single_file_path_publish_drops_newly_ignored_file() {
    let lab = Lab::new("snap-w14-1-single");
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "keep");
    lab.write(&w1, "local.tmp", "v1\n");
    let p1 = lab.ok(&w1, &["publish"]);
    assert!(tree_files(&lab, &w1, p1["published"].as_str().unwrap()).contains(&"local.tmp".into()));

    lab.write(&w1, ".gitignore", "local.tmp\n");
    lab.write(&w1, "local.tmp", "v2-secret\n");
    let p2 = lab.ok(&w1, &["publish", "--path", "local.tmp"]);
    assert_eq!(p2["snapshot"], "paths", "{p2}");
    let v2 = p2["published"].as_str().unwrap();
    let files = tree_files(&lab, &w1, v2);
    assert!(
        !files.contains(&"local.tmp".into()),
        "must drop newly ignored file: {files:?}"
    );
    assert!(files.contains(&"f.txt".into()), "{files:?}");
}

/// W14 #1 (`followCommand` / `SnapshotScope::Named`): a newly ignored file in
/// `paths` passed to `snapshot_named` is also pruned rather than leaked.
#[cfg(unix)]
#[test]
fn follow_command_named_snapshot_drops_newly_ignored_file() {
    let lab = Lab::new("snap-w14-1-named");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    // Seed w1 with an untracked file that gets cached in aigit-index.
    lab.set_line(&w1, "f.txt", 2, "w1-edit");
    lab.write(&w1, "scratch.tmp", "cached\n");
    lab.ok(&w1, &["publish"]);

    // w2 lands `.gitignore` ignoring `scratch.tmp` AND a new file `new.txt`.
    lab.write(&w2, ".gitignore", "scratch.tmp\n");
    lab.write(&w2, "new.txt", "from-main\n");
    lab.ok(&w2, &["land"]);
    lab.settle();

    // Configure a followCommand on w1 that writes main's `.gitignore` and `new.txt`.
    let script = lab.root.join("follow.sh");
    common::write_exec(
        &script,
        "#!/bin/sh\nprintf 'scratch.tmp\\n' > .gitignore\nprintf 'from-main\\n' > new.txt\n",
    );
    lab.git(
        &lab.repo(),
        &["config", "extensions.worktreeConfig", "true"],
    );
    lab.git(
        &w1,
        &[
            "config",
            "--worktree",
            "aigit.followCommand",
            script.to_str().unwrap(),
        ],
    );
    lab.ok(&w1, &["sync"]);
    let st = lab.ok(&w1, &["status"]);
    let commit = st["status"]["version"]["commit"].as_str().unwrap();
    let files = tree_files(&lab, &w1, commit);
    assert!(
        !files.contains(&"scratch.tmp".into()),
        "named snapshot must not keep newly ignored file: {files:?}"
    );
}

/// W14 #2: `publish --path <ignored-dir>` returns a clear `path` error instead
/// of falling back to a full scan and pulling in unrelated edits outside the dir.
#[test]
fn ignored_directory_path_is_rejected_without_full_scan_fallback() {
    let lab = Lab::new("snap-w14-2-ignored-dir");
    let w1 = lab.connect("w1");
    lab.write(&w1, ".gitignore", "ign/\n");
    lab.git(&w1, &["add", ".gitignore"]);
    lab.git(&w1, &["commit", "-q", "-m", "ignore ign"]);
    lab.ok(&w1, &["land"]);
    lab.settle();

    lab.write(&w1, "ign/a.txt", "ignored\n");
    lab.write(&w1, "other.txt", "unrelated\n");

    // Rejected even before any trusted index exists, and never publishes `other.txt`.
    let r = lab.run(&w1, &["publish", "--path", "ign"], &[], None);
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(r.json["error"], "path", "{}", r.out);
    assert!(
        lab.ok(&w1, &["status"])["status"].is_null(),
        "must not fall back and open a change"
    );

    // Also rejected when a trusted index already exists.
    lab.set_line(&w1, "f.txt", 2, "seed");
    lab.ok(&w1, &["publish"]);
    lab.write(&w1, "unlisted.txt", "must-not-publish\n");
    let r2 = lab.run(&w1, &["publish", "--path", "ign"], &[], None);
    assert_eq!(r2.code, 1, "{}", r2.out);
    assert_eq!(r2.json["error"], "path", "{}", r2.out);
    let latest = lab.ok(&w1, &["status"])["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!tree_files(&lab, &w1, &latest).contains(&"unlisted.txt".into()));
}

/// W14 #3: intermediate segments must be real directories (no lexical `..` over
/// regular files or missing segments) and `.git` traversal is always rejected.
#[test]
fn non_dir_intermediate_and_dotgit_traversal_paths_are_rejected() {
    let lab = Lab::new("snap-w14-3-paths");
    let w1 = lab.connect("w1");
    lab.write(&w1, "real/a.txt", "hello\n");
    lab.write(&w1, "real/b.txt", "world\n");
    lab.git(&w1, &["add", "real"]);
    lab.git(&w1, &["commit", "-q", "-m", "add real"]);
    lab.ok(&w1, &["land"]);
    lab.settle();

    lab.write(&w1, "real/b.txt", "edited\n");
    lab.write(&w1, "other.txt", "unrelated\n");
    lab.set_line(&w1, "f.txt", 2, "seed");
    lab.ok(&w1, &["publish"]);
    let before_commit = lab.ok(&w1, &["status"])["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    for bad in [
        "real/a.txt/..",
        "real/a.txt/child.txt",
        "real/a.txt/",
        ".git/../f.txt",
        "real/.git/../b.txt",
        "missing_dir/../f.txt",
    ] {
        let r = lab.run(&w1, &["publish", "--path", bad], &[], None);
        assert_eq!(r.code, 1, "expected reject for {bad}: {}", r.out);
        assert_eq!(
            r.json["error"], "path",
            "expected path error for {bad}: {}",
            r.out
        );
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(w1.join(".git"), w1.join("glink")).unwrap();
        for bad in ["glink/../f.txt", "glink/config"] {
            let r = lab.run(&w1, &["publish", "--path", bad], &[], None);
            assert_eq!(r.code, 1, "expected reject for {bad}: {}", r.out);
            assert_eq!(
                r.json["error"], "path",
                "expected path error for {bad}: {}",
                r.out
            );
        }
    }

    // No rejected path fell back to publishing a new version.
    let after_commit = lab.ok(&w1, &["status"])["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(after_commit, before_commit);
}

/// W14 #4: if the worktree disappears mid-snapshot (after `git add`), aigit
/// reports `worktree_missing` and leaves the previous `aigit-index` untouched
/// with no temp file left behind.
#[cfg(unix)]
#[test]
fn mid_snapshot_worktree_vanish_reports_worktree_missing_and_preserves_index() {
    let lab = Lab::new("snap-w14-4-vanish");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "v1");
    lab.ok(&w1, &["publish"]);

    let gitdir = PathBuf::from(lab.git(&w1, &["rev-parse", "--absolute-git-dir"]));
    let idx_path = gitdir.join("aigit-index");
    let idx_before = fs::read(&idx_path).unwrap();

    // Wrapper runs real `git add` and deletes `w1` immediately afterward.
    let fakebin = lab.root.join("fakebin");
    fs::create_dir_all(&fakebin).unwrap();
    let real_git = std::process::Command::new("which")
        .arg("git")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap();
    let wrapper = fakebin.join("git");
    common::write_exec(
        &wrapper,
        &format!(
            "#!/bin/sh\n\"{real_git}\" \"$@\"\nrc=$?\nfor a in \"$@\"; do\n  if [ \"$a\" = \"add\" ]; then\n    rm -rf \"{}\"\n    break\n  fi\ndone\nexit $rc\n",
            w1.display()
        ),
    );
    let path_env = format!(
        "{}:{}",
        fakebin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    lab.set_line(&w1, "f.txt", 3, "v2-vanish");
    let r = lab.run(&w1, &["publish"], &[("PATH", path_env.as_str())], None);
    assert_eq!(r.code, 1, "{}", r.out);
    assert_eq!(r.json["error"], "worktree_missing", "{}", r.out);
    assert_eq!(
        fs::read(&idx_path).unwrap(),
        idx_before,
        "atomic temp index must preserve previous aigit-index on mid-snapshot vanish"
    );
    let leftovers: Vec<_> = fs::read_dir(&gitdir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("aigit-index.tmp")
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp index must be cleaned up: {leftovers:?}"
    );
}

/// Read-only staging in `catch_up`: when `spread` skips a workdir because of
/// overlapping local edits (even unpublished edits after the last `publish`),
/// `aigit-index` and private-index trust must stay intact so a subsequent
/// `publish --path` stays on `"paths"` without pulling in unrelated files.
/// Control: a workdir whose edits are disjoint still catches up normally.
#[test]
fn spread_skip_with_unpublished_edit_preserves_index_and_trust() {
    let lab = Lab::new("snap-spread-skip-unpub");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let w3 = lab.connect("w3");

    // w1 establishes a trusted private index at v1.
    lab.set_line(&w1, "f.txt", 8, "w1-v1");
    let first = lab.ok(&w1, &["publish"]);
    assert_eq!(first["snapshot"], "full", "{first}");

    let gitdir = PathBuf::from(lab.git(&w1, &["rev-parse", "--absolute-git-dir"]));
    let idx_path = gitdir.join("aigit-index");
    let idx_before = fs::read(&idx_path).unwrap();
    let stamp_before = aigit_core::platform::file_stamp(&idx_path).unwrap();

    // w1 makes an unpublished edit on f.txt plus an unlisted edit elsewhere.
    // w3 (control) edits only an unrelated file.
    lab.set_line(&w1, "f.txt", 8, "w1-v2");
    lab.write(&w1, "unlisted.txt", "do-not-pull\n");
    lab.write(&w3, "own.txt", "keep-own\n");

    // w2 lands a disjoint line of f.txt; `spread` skips w1 (overlap on f.txt)
    // and catches up w3 (control).
    lab.set_line(&w2, "f.txt", 2, "w2-landed");
    let landed = lab.ok(&w2, &["land"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
    lab.settle();

    // Control: w3 caught up cleanly while preserving its own file.
    assert_eq!(lab.line(&w3, "f.txt", 2), "w2-landed");
    assert_eq!(lab.read(&w3, "own.txt"), "keep-own\n");

    // Skipped w1 must not have rewritten `aigit-index` or broken index trust.
    assert_eq!(
        fs::read(&idx_path).unwrap(),
        idx_before,
        "skipped spread must not overwrite aigit-index"
    );
    assert_eq!(
        aigit_core::platform::file_stamp(&idx_path).unwrap(),
        stamp_before,
        "skipped spread must not rewrite aigit-index"
    );
    let next = lab.ok(&w1, &["publish", "--path", "f.txt"]);
    assert_eq!(next["snapshot"], "paths", "{next}");
    let commit = next["published"].as_str().unwrap();
    let files = tree_files(&lab, &w1, commit);
    assert!(
        !files.contains(&"unlisted.txt".into()),
        "paths publish must not fall back and pull in unlisted.txt: {files:?}"
    );
    assert!(
        lab.git(&w1, &["show", &format!("{commit}:f.txt")])
            .contains("w1-v2")
    );
}

/// Unified `check-ignore` rule: a git-ignored directory whose name starts with
/// `:` must be rejected as `path` (never treated as git pathspec magic and
/// silently falling back to a full scan), while a non-ignored `:` directory
/// succeeds on the fast `paths` scan.
#[cfg(unix)]
#[test]
fn ignored_directory_with_leading_colon_is_rejected_without_fallback() {
    let lab = Lab::new("snap-colon-ignored-dir");
    let w1 = lab.connect("w1");
    lab.write(&w1, ".gitignore", ":ign/\n");
    lab.git(&w1, &["add", ".gitignore"]);
    lab.git(&w1, &["commit", "-q", "-m", "ignore :ign"]);
    lab.ok(&w1, &["land"]);
    lab.settle();

    lab.write(&w1, ":ign/secret.txt", "secret\n");
    lab.write(&w1, "unrelated.txt", "must-not-publish\n");

    // Failure guard: `:ign` must be rejected with `path`, opening no change.
    let rej = lab.run(&w1, &["publish", "--path", ":ign"], &[], None);
    assert_eq!(rej.code, 1, "{}", rej.out);
    assert_eq!(rej.json["error"], "path", "{}", rej.out);
    assert!(
        lab.ok(&w1, &["status"])["status"].is_null(),
        "rejected :ign must not fall back to full scan"
    );

    // Control: a non-ignored directory starting with `:` works in `paths` mode.
    lab.write(&w1, ":kept/a.txt", "v1\n");
    let seed = lab.ok(&w1, &["publish"]);
    assert_eq!(seed["snapshot"], "full", "{seed}");
    lab.write(&w1, ":kept/a.txt", "v2\n");
    let ok = lab.ok(&w1, &["publish", "--path", ":kept"]);
    assert_eq!(ok["snapshot"], "paths", "{ok}");
    let commit = ok["published"].as_str().unwrap();
    assert_eq!(
        lab.git(&w1, &["show", &format!("{commit}::kept/a.txt")]),
        "v2"
    );
}
