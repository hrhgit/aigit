mod common;
use common::Lab;

#[test]
fn r05_sync_with_resolved_head_conflict_keeps_other_lines_out_of_head() {
    let lab = Lab::new("r05-resolve-commit");
    let w = lab.connect("w");
    let other = lab.connect("other");
    lab.no_follow();
    lab.set_line(&w, "f.txt", 2, "local commit");
    lab.git(&w, &["commit", "-qam", "local"]);
    lab.set_line(&other, "f.txt", 2, "main wins");
    lab.quiet(&other, &["land"]);
    lab.set_line(&w, "f.txt", 2, "main wins");
    lab.set_line(&w, "f.txt", 8, "uncommitted");
    lab.quiet(&w, &["sync"]);
    let committed = lab.git(&w, &["show", "HEAD:f.txt"]);
    assert_eq!(committed.lines().nth(1), Some("main wins"));
    assert_eq!(committed.lines().nth(7), Some("8"));
    assert_eq!(lab.line(&w, "f.txt", 8), "uncommitted");
}
