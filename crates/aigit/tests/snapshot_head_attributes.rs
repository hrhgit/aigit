//! A cached private index must follow Git's authoritative tree attributes when
//! the worktree's HEAD moves.

#[cfg(unix)]
use crate::common::Lab;
#[cfg(unix)]
use std::fs;

#[cfg(unix)]
#[test]
fn publish_keeps_committed_mode_when_filemode_detection_is_disabled() {
    let lab = Lab::new("snapshot-head-filemode");
    let repo = lab.repo();
    lab.git(&repo, &["config", "core.fileMode", "false"]);
    lab.quiet(&repo, &["publish"]);
    // Publish an edit, then run a no-op publish to record trust for the index.
    lab.write(&repo, "f.txt", "warm trusted private index\n");
    lab.quiet(&repo, &["publish"]);
    lab.quiet(&repo, &["publish"]);
    let private_index = repo.join(".git/aigit-index");
    assert!(
        private_index.is_file(),
        "the first publish should warm the cache"
    );
    let state_path = repo.join(".git/aigit-work.json");
    let old_head = lab.git(&repo, &["rev-parse", "HEAD"]);
    let state: serde_json::Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(state["index_head"], old_head);

    // Record the mode change in Git's index even though this filesystem is
    // configured to ignore chmod-based worktree detection.
    lab.git(&repo, &["update-index", "--chmod=+x", "f.txt"]);
    lab.git(&repo, &["commit", "-qm", "make tracked file executable"]);
    let new_head = lab.git(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(new_head, old_head);
    let state: serde_json::Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(state["index_head"], old_head);
    assert_eq!(
        lab.git(&repo, &["ls-tree", "HEAD", "f.txt"])
            .split_whitespace()
            .next(),
        Some("100755")
    );

    let run = lab.run(&repo, &["publish"], &[], None);
    let result = run.json;

    assert!(
        result["published"].is_null(),
        "an unchanged worktree must not publish the stale cached mode: {result}, stderr={}",
        run.err
    );
    assert_eq!(
        lab.git(&repo, &["ls-tree", "HEAD", "f.txt"])
            .split_whitespace()
            .next(),
        Some("100755"),
        "publish must not revert the committed mode"
    );
}

#[cfg(unix)]
#[test]
fn publish_keeps_committed_symlink_when_symlink_detection_is_disabled() {
    use std::os::unix::fs::symlink;

    let lab = Lab::new("snapshot-head-symlinks");
    let repo = lab.repo();
    lab.git(&repo, &["config", "core.symlinks", "false"]);
    lab.quiet(&repo, &["publish"]);
    // Publish an edit, then run a no-op publish to record trust for the index.
    lab.write(&repo, "f.txt", "warm trusted private index\n");
    lab.quiet(&repo, &["publish"]);
    lab.quiet(&repo, &["publish"]);
    let private_index = repo.join(".git/aigit-index");
    assert!(private_index.is_file());

    fs::remove_file(repo.join("f.txt")).unwrap();
    symlink("g.txt", repo.join("f.txt")).unwrap();
    lab.git(&repo, &["add", "-A"]);
    lab.git(
        &repo,
        &["commit", "-qm", "replace tracked file with symlink"],
    );
    let mode = || {
        lab.git(&repo, &["ls-tree", "HEAD", "f.txt"])
            .split_whitespace()
            .next()
            .map(str::to_owned)
    };
    assert_eq!(mode().as_deref(), Some("120000"));

    let result = lab.quiet(&repo, &["publish"]);

    assert!(
        result["published"].is_null(),
        "an unchanged worktree must not publish the stale cached entry type: {result}"
    );
    assert_eq!(
        mode().as_deref(),
        Some("120000"),
        "publish must not revert the committed entry type"
    );
}
