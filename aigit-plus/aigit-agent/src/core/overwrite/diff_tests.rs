use super::*;
use std::fs;
use std::process::Command;

struct Repo(tempfile::TempDir);

impl Repo {
    fn new() -> Self {
        let repo = Repo(tempfile::tempdir().unwrap());
        repo.git(&["init", "-q"]);
        repo
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(self.0.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn blob(&self, content: &[u8]) -> String {
        fs::write(self.0.path().join("blob.tmp"), content).unwrap();
        self.git(&["hash-object", "-w", "blob.tmp"])
    }

    /// What `now` lost of main's step from `read` to `main`.
    fn lost(&self, read: &str, main: &str, now: Option<&str>, unread: &[FileHunk]) -> Option<Lost> {
        let path = "a [1] b.txt";
        let file = self.0.path().join(path);
        match now {
            Some(text) => fs::write(file, text).unwrap(),
            None => _ = fs::remove_file(file),
        }
        let arrived = Arrived {
            old: self.blob(read.as_bytes()),
            new: self.blob(main.as_bytes()),
            ..Arrived::default()
        };
        lost(
            &Place::dummy(self.0.path().to_owned()),
            path,
            &arrived,
            unread,
        )
        .unwrap()
    }
}

fn shown(lost: Option<Lost>) -> Vec<String> {
    lost.map(|l| l.shown).unwrap_or_default()
}

const READ: &str = "one\ntwo\nthree\nfour\nfive\n";

#[test]
fn stale_content_loses_additions_and_brings_removals_back() {
    let repo = Repo::new();
    let main = "one\nTWO\nthree\nfive\nsix\n";
    let lost = repo
        .lost(READ, main, Some("zero\none\ntwo\nthree\nfour\nfive\n"), &[])
        .unwrap();
    assert_eq!(lost.shown, ["+TWO", "-four", "+six"]);
    assert_eq!(lost.spot(), "第 2 行、第 3 行后删了 1 行、第 5 行");
}

#[test]
fn content_that_is_still_there_is_not_lost() {
    let repo = Repo::new();
    let main = "one\nTWO\nthree\nfour\nfive\nsix\n";
    // The same as main, with own lines, and moved or indented elsewhere.
    for now in [
        main,
        "mine\none\nTWO\nthree\nfour\nmine\nfive\nsix\n",
        "six\none\nthree\nfour\nfive\n  TWO\n",
        "one\r\nTWO\r\nthree\r\nfour\r\nfive\r\nsix\r\n",
    ] {
        assert_eq!(repo.lost(READ, main, Some(now), &[]), None, "{now:?}");
    }
    assert_eq!(
        shown(repo.lost(READ, main, Some("one\nTWO\nmine\n"), &[])),
        ["+six"]
    );
}

#[test]
fn repeated_and_moved_lines_do_not_hide_a_loss() {
    let repo = Repo::new();
    // Main adds a second `two`; the line that was there before does not count.
    assert_eq!(
        shown(repo.lost("two\nx\n", "two\nx\ntwo\n", Some("two\nx\n"), &[])),
        ["+two"]
    );
    // Main moves a line; the old order comes back.
    assert!(
        repo.lost("a\nb\nc\nd\n", "b\nc\nd\na\n", Some("a\nb\nc\nd\n"), &[])
            .is_some()
    );
}

#[test]
fn only_unread_stretches_count() {
    let repo = Repo::new();
    let main = "one\nTWO\nthree\nfour\nFIVE\n";
    let unread = [FileHunk {
        start: 5,
        len: 1,
        ..FileHunk::default()
    }];
    assert_eq!(
        shown(repo.lost(READ, main, Some("mine\n"), &unread)),
        ["+FIVE"]
    );
    assert_eq!(repo.lost(READ, main, Some("mine\nFIVE\n"), &unread), None);
}

#[test]
fn a_missing_file_has_lost_everything_and_binary_is_compared_whole() {
    let repo = Repo::new();
    assert_eq!(shown(repo.lost("a\n", "a\nb\n", None, &[])), ["+b"]);
    let (read, main) = ("\0a", "\0b");
    assert_eq!(repo.lost(read, main, Some(main), &[]), None);
    assert_eq!(
        repo.lost(read, main, Some(read), &[]).unwrap().spot(),
        "整个文件"
    );
}

#[test]
fn a_file_main_added_is_compared_as_all_new() {
    let repo = Repo::new();
    fs::write(repo.0.path().join("new.txt"), "mine\nkept\n").unwrap();
    let arrived = Arrived {
        old: "0".repeat(40),
        new: repo.blob(b"kept\ngone\n"),
        ..Arrived::default()
    };
    let place = Place::dummy(repo.0.path().to_owned());
    let lost = lost(&place, "new.txt", &arrived, &[]).unwrap().unwrap();
    assert_eq!(lost.shown, ["+gone"]);
}

#[test]
fn a_patch_line_that_looks_like_a_header_stays_content() {
    let edits = edits_in("--- a/x\n+++ b/x\n@@ -3,2 +3 @@ fn x\n--- old\n-@@ -1 +1 @@\n+++ new\n");
    assert_eq!(
        edits,
        [Edit {
            old_start: 3,
            old: vec!["-- old".into(), "@@ -1 +1 @@".into()],
            new_start: 3,
            new: vec!["++ new".into()],
        }]
    );
}
