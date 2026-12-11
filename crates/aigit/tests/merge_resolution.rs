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

#[test]
fn whole_path_resolutions_finish_in_one_sync() {
    for kind in ["binary", "modify-delete", "delete-modify"] {
        let lab = Lab::new(kind);
        let local = lab.connect("local");
        let peer = lab.connect("peer");
        lab.no_follow();
        if kind == "delete-modify" {
            lab.git(&local, &["rm", "f.txt"]);
        } else {
            std::fs::write(local.join("f.txt"), b"mine\0bytes").unwrap();
        }
        lab.git(&local, &["commit", "-qam", "local"]);
        if kind == "modify-delete" {
            std::fs::remove_file(peer.join("f.txt")).unwrap();
        } else {
            std::fs::write(peer.join("f.txt"), b"peer\0bytes").unwrap();
        }
        lab.quiet(&peer, &["land"]);
        lab.quiet(&local, &["merge"]);
        if kind == "delete-modify" {
            std::fs::remove_file(local.join("f.txt")).unwrap();
        } else {
            std::fs::write(local.join("f.txt"), b"chosen\0bytes").unwrap();
        }
        lab.quiet(&local, &["sync"]);
        let (rc, _) = lab.git_code(&local, &["cat-file", "-e", "HEAD:f.txt"]);
        if kind == "delete-modify" {
            assert_ne!(rc, 0);
        } else {
            assert_eq!(rc, 0);
            assert_eq!(
                lab.git(&local, &["rev-parse", "HEAD:f.txt"]),
                lab.git(&local, &["hash-object", "f.txt"])
            );
        }
    }
}
