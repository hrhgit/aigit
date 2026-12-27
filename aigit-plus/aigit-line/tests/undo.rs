use aigit_plugin_kit::testing::TestRepo;
use serde_json::json;
use std::path::PathBuf;

fn setup(name: &str) -> (TestRepo, PathBuf) {
    let bin = env!("CARGO_BIN_EXE_aigit-line");
    let mut lab = TestRepo::new("aigit-line", name, bin);
    lab.link_bin(bin, "aigit-line");
    lab.set_env("AIGIT_NO_RUNNER", "1");
    lab.write(&lab.repo, ".gitignore", "*.tmp\n");
    lab.write(
        &lab.repo,
        "one/a",
        "first\nkeep1\nkeep2\nkeep3\nkeep4\nlast\n",
    );
    lab.write(&lab.repo, "one/b", "b\n");
    lab.write(&lab.repo, "two/c", "c\n");
    lab.git(&lab.repo, &["add", "."]);
    lab.git(&lab.repo, &["commit", "-qm", "initial"]);
    lab.init_aigit();
    let work = lab.connect("work");
    (lab, work)
}

#[test]
fn undo_in_one_directory_preserves_later_changes_and_the_index() {
    let (lab, work) = setup("undo");
    lab.write(&work, "one/a", "new\nkeep1\nkeep2\nkeep3\nkeep4\nlast\n");
    lab.write(&work, "two/c", "also changed\n");
    lab.aigit(&work, &["land", "-m", "both"]);
    let commit = lab.main_commit();
    lab.write(&work, "one/a", "new\nkeep1\nkeep2\nkeep3\nkeep4\nlater\n");
    lab.git(&work, &["add", "one/a"]);
    let index = lab.git(&work, &["write-tree"]);
    let head = lab.git(&work, &["rev-parse", "HEAD"]);
    let result = lab.aigit(&work, &["line", "undo", &commit, "--only", "one"]);
    assert_eq!(result["files"], json!(["one/a"]));
    assert_eq!(result["other_files"], json!(["two/c"]));
    assert_eq!(
        lab.read(&work, "one/a"),
        "first\nkeep1\nkeep2\nkeep3\nkeep4\nlater\n"
    );
    assert_eq!(lab.read(&work, "two/c"), "also changed\n");
    assert_eq!(lab.git(&work, &["write-tree"]), index);
    assert_eq!(lab.git(&work, &["rev-parse", "HEAD"]), head);
}

#[test]
fn all_files_survive_conflicting_undo() {
    let (lab, work) = setup("conflict");
    lab.write(&work, "one/a", "new\nkeep1\nkeep2\nkeep3\nkeep4\nlast\n");
    lab.write(&work, "one/b", "also changed\n");
    lab.aigit(&work, &["land", "-m", "both"]);
    let commit = lab.main_commit();
    let current = "different\nkeep1\nkeep2\nkeep3\nkeep4\nlast\n";
    lab.write(&work, "one/a", current);
    let r = lab.aigit_raw(
        &work,
        &["line", "undo", &commit, "--only", "one"],
        &[],
        None,
    );
    assert_eq!(r.code, 1, "{} {}", r.out, r.err);
    assert_eq!(r.json["error"], "conflict");
    assert_eq!(r.json["data"]["paths"], json!(["one/a"]));
    assert_eq!(lab.read(&work, "one/a"), current);
    assert_eq!(lab.read(&work, "one/b"), "also changed\n");
}

#[test]
fn back_removes_later_files_and_never_overwrites_ignored_files() {
    let (lab, work) = setup("back");
    let first = lab.main_commit();
    lab.write(&work, "one/new", "new\n");
    lab.write(&work, "one/keep.tmp", "ignored\n");
    lab.write(&work, "two/c", "other directory\n");
    lab.aigit(&work, &["line", "back", &first, "one"]);
    assert!(!work.join("one/new").exists());
    assert_eq!(lab.read(&work, "two/c"), "other directory\n");
    assert_eq!(lab.read(&work, "one/keep.tmp"), "ignored\n");

    lab.write(&work, "one/new.tmp", "old tracked contents\n");
    lab.git(&work, &["add", "-f", "one/new.tmp"]);
    lab.git(&work, &["commit", "-qm", "include force-added file"]);
    let commit = lab.git(&work, &["rev-parse", "HEAD"]);
    let other = lab.connect("other");
    lab.write(&other, "one/new.tmp", "ignored user contents\n");
    lab.write(&other, "one/b", "local\n");
    let r = lab.aigit_raw(&other, &["line", "back", &commit, "one"], &[], None);
    assert_eq!(r.code, 1, "{} {}", r.out, r.err);
    assert_eq!(r.json["error"], "occupied");
    assert_eq!(lab.read(&other, "one/new.tmp"), "ignored user contents\n");
    assert_eq!(lab.read(&other, "one/b"), "local\n");
}

#[test]
fn back_cannot_replace_a_file_above_the_requested_directory() {
    let (lab, work) = setup("scope-blocker");
    let first = lab.main_commit();
    std::fs::remove_dir_all(work.join("one")).unwrap();
    lab.write(&work, "one", "a later file\n");
    let r = lab.aigit_raw(&work, &["line", "back", &first, "one/a"], &[], None);
    assert_eq!(r.code, 1, "{} {}", r.out, r.err);
    assert_eq!(r.json["error"], "outside_scope");
    assert_eq!(r.json["data"]["paths"], json!(["one"]));
    assert_eq!(lab.read(&work, "one"), "a later file\n");
    assert_eq!(lab.read(&work, "two/c"), "c\n");
}
