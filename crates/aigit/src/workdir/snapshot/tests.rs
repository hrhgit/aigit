use super::ignore::{
    is_root_spec, is_rule_path, pack_nul_paths, parse_nul_paths, path_is_or_under,
    path_is_strictly_under,
};
use super::walk::files_below;
use super::{INDEX, SnapshotScope};
use crate::center::Center;
use crate::workdir::WorkDir;
use crate::workdir::state::TreeMove;
use crate::workdir::write::WriteStep;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

struct TempRepo {
    root: PathBuf,
}

impl TempRepo {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "aigit-snap-unit-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(&self.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &self.root)
            .env("GIT_AUTHOR_NAME", "tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
            .env("GIT_COMMITTER_NAME", "tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn init_center(&self) -> Center {
        self.git(&["init", "-q", "-b", "main"]);
        fs::write(self.root.join("f.txt"), "seed\n").unwrap();
        self.git(&["add", "f.txt"]);
        self.git(&["commit", "-q", "-m", "init"]);
        Center::init(&self.root.join(".git"), &self.root, None).unwrap()
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn ignore_and_path_helpers_cover_rules_nul_and_prefixes() {
    assert!(is_root_spec(b"."));
    assert!(!is_root_spec(b"sub"));

    assert!(is_rule_path(b".gitignore"));
    assert!(is_rule_path(b"sub/.GitAttributes"));
    assert!(is_rule_path(b".gitignore/nested"));
    assert!(!is_rule_path(b"sub/f.txt"));

    assert!(path_is_or_under(b"sub", b"sub"));
    assert!(path_is_or_under(b"sub/a.txt", b"sub"));
    assert!(!path_is_or_under(b"sub2/a.txt", b"sub"));
    assert!(!path_is_strictly_under(b"sub", b"sub"));
    assert!(path_is_strictly_under(b"sub/a.txt", b"sub"));

    let packed = pack_nul_paths([b"a.txt".as_slice(), b"dir/b.txt".as_slice()]);
    assert_eq!(packed, b"a.txt\0dir/b.txt\0");
    assert_eq!(
        parse_nul_paths(&packed),
        vec![b"a.txt".to_vec(), b"dir/b.txt".to_vec()]
    );
}

#[test]
fn files_below_collects_subtree_and_skips_embedded_repos() {
    let tmp = TempRepo::new("files-below");
    fs::create_dir_all(tmp.root.join("dir/sub")).unwrap();
    fs::write(tmp.root.join("dir/a.txt"), "a").unwrap();
    fs::write(tmp.root.join("dir/sub/b.txt"), "b").unwrap();
    fs::create_dir_all(tmp.root.join("dir/nested/.git")).unwrap();
    fs::write(tmp.root.join("dir/nested/ignored.txt"), "inside").unwrap();

    let mut found = BTreeSet::new();
    let mut odd = Vec::new();
    files_below(&tmp.root, "dir", &mut found, &mut odd);

    assert!(odd.is_empty(), "{odd:?}");
    assert_eq!(
        found,
        BTreeSet::from(["dir/a.txt".to_string(), "dir/sub/b.txt".to_string()])
    );
}

#[test]
fn read_only_and_uncommitted_staged_snapshots_preserve_private_index_and_trust() {
    let tmp = TempRepo::new("ro-vs-commit");
    let center = tmp.init_center();
    let mut wd = WorkDir::open(&center, &tmp.root).unwrap();
    let head = wd.head().unwrap();

    // Seed private index and trust triple.
    let seed_tree = wd.snapshot(&center).unwrap();
    wd.state.change = Some("c1".into());
    wd.state.last_version = Some("v1".into());
    wd.state.last_tree = Some(seed_tree.clone());
    wd.state.last_base = Some(head.clone());
    wd.remember_index_snapshot(&seed_tree, &head, &head)
        .unwrap();
    let idx_path = wd.gitdir.join(INDEX);
    let idx_before = fs::read(&idx_path).unwrap();

    // Edit file on disk without publishing yet.
    fs::write(tmp.root.join("f.txt"), "edited\n").unwrap();

    // 1. `peek_tree` returns the updated tree without touching `aigit-index` or trust.
    let peeked = wd.peek_tree(&center).unwrap();
    assert_ne!(peeked, seed_tree);
    assert_eq!(fs::read(&idx_path).unwrap(), idx_before);
    assert_eq!(
        wd.trusted_prev_tree(&head, &head).as_deref(),
        Some(seed_tree.as_str())
    );

    // 2. `peek_tree_for_step` takes immutable `&WorkDir` and returns the exact same tree.
    let step = WriteStep::follow(
        ".".into(),
        "refs/heads/main".into(),
        head.clone(),
        head.clone(),
        TreeMove {
            from: seed_tree.clone(),
            to: seed_tree.clone(),
        },
    );
    let wd_ref: &WorkDir = &wd;
    assert_eq!(wd_ref.peek_tree_for_step(&step).unwrap(), peeked);
    assert_eq!(fs::read(&idx_path).unwrap(), idx_before);

    // 3. Dropping `stage_snapshot` without `commit` leaves `aigit-index` and trust intact.
    let staged_drop = wd.stage_snapshot(&center).unwrap();
    assert_eq!(staged_drop.tree(), peeked);
    drop(staged_drop);
    assert_eq!(fs::read(&idx_path).unwrap(), idx_before);
    assert_eq!(
        wd.trusted_prev_tree(&head, &head).as_deref(),
        Some(seed_tree.as_str())
    );

    // 4. `SnapshotScope::UserPaths` edits `last_tree` directly without rewriting `aigit-index`.
    let path_snap = wd
        .snapshot_scope(
            &center,
            SnapshotScope::UserPaths {
                paths: &[PathBuf::from("f.txt")],
                current_dir: Path::new(&tmp.root),
                base: &head,
                head: &head,
            },
        )
        .unwrap();
    assert_eq!(path_snap.mode, "paths");
    assert_eq!(path_snap.tree, peeked);
    assert_eq!(fs::read(&idx_path).unwrap(), idx_before);
    assert_eq!(wd.trusted_prev_tree(&head, &head), None);

    // 5. Explicitly committing `stage_snapshot` updates `aigit-index` and clears trust.
    wd.state.last_tree = Some(seed_tree.clone());
    wd.remember_index_snapshot(&seed_tree, &head, &head)
        .unwrap();
    let staged_commit = wd.stage_snapshot(&center).unwrap();
    staged_commit.commit(&mut wd).unwrap();
    assert_ne!(fs::read(&idx_path).unwrap(), idx_before);
    assert_eq!(wd.trusted_prev_tree(&head, &head), None);
}

#[test]
fn full_snapshot_rebuilds_a_private_index_when_head_is_unborn() {
    let tmp = TempRepo::new("unborn-head");
    let center = tmp.init_center();
    let mut wd = WorkDir::open(&center, &tmp.root).unwrap();

    // Warm aigit-index and its trust record, then make an unborn branch.
    let head = wd.head().unwrap();
    let seed_tree = wd.snapshot(&center).unwrap();
    wd.state.change = Some("c1".into());
    wd.state.last_version = Some("v1".into());
    wd.state.last_tree = Some(seed_tree.clone());
    wd.state.last_base = Some(head.clone());
    wd.remember_index_snapshot(&seed_tree, &head, &head)
        .unwrap();
    tmp.git(&["checkout", "--orphan", "empty"]);
    tmp.git(&["rm", "-rf", "."]);
    assert!(wd.head_opt().unwrap().is_none());

    let empty = wd.snapshot(&center).unwrap();
    let listed = wd
        .git
        .exec_bytes(&["ls-tree", "-r", "--name-only", "-z", &empty], &[], None)
        .unwrap();
    assert_eq!(listed.code, 0, "{}", listed.stderr);
    assert!(listed.stdout.is_empty());
    let index_path = wd.gitdir.join(INDEX);
    let index = index_path.to_string_lossy().into_owned();
    let entries = wd
        .git
        .exec_bytes(
            &["ls-files", "--cached", "-z"],
            &[("GIT_INDEX_FILE", &index)],
            None,
        )
        .unwrap();
    assert_eq!(entries.code, 0, "{}", entries.stderr);
    assert!(entries.stdout.is_empty());
}
