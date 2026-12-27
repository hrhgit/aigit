//! Regression tests for round-5 merge resolution followups:
//! X16 (legitimate `<dir>~<7+hex>` filename and `_0` sidecars) and
//! X17 (untouched non-UTF-8 file in a colliding fallback directory).
mod common;

use common::Lab;
use serde_json::json;
use std::fs;
use std::path::Path;

#[cfg(all(unix, not(target_os = "macos")))]
fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn commit_all(lab: &Lab, dir: &Path, msg: &str) {
    lab.git(dir, &["add", "-A"]);
    lab.git(dir, &["commit", "-q", "-m", msg]);
}

/// X16: a legitimate file named `d~1234567` conflicting alongside directory
/// `d/inside.txt` must not be mistaken for a file/dir collision sidecar:
/// resolving markers in `d~1234567` must unblock `sync`, and `finalize`
/// (`resolved_tree`) must not pull uncommitted edits on `d/inside.txt` into HEAD.
#[test]
fn x16_legitimate_tilde_hex_filename_resolves_and_keeps_unrelated_dir_clean() {
    let lab = Lab::new("x16-tilde-hex");
    let repo = lab.repo();
    lab.write(&repo, "d/inside.txt", "1\n2\n3\n4\n5\n");
    lab.write(&repo, "d~1234567", "t0\n");
    commit_all(&lab, &repo, "add d and tilde file");
    lab.quiet(&repo, &["status", "--no-plugins"]);

    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    lab.no_follow();

    // Peer edits both `d/inside.txt` line 1 and `d~1234567`, then lands.
    lab.set_line(&peer, "d/inside.txt", 1, "peer-1");
    lab.write(&peer, "d~1234567", "peer-t\n");
    lab.quiet(&peer, &["land", "-m", "peer", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    // w1 commits a conflicting edit to `d~1234567` and leaves an UNCOMMITTED
    // edit on `d/inside.txt` line 5.
    lab.write(&w1, "d~1234567", "local-t\n");
    commit_all(&lab, &w1, "local tilde");
    lab.set_line(&w1, "d/inside.txt", 5, "UNCOMMITTED-5");

    let merged = lab.ok(&w1, &["merge"]);
    assert_eq!(merged["unresolved"], json!(["d~1234567"]), "{merged}");

    // Resolving markers in `d~1234567` (keeping the file on disk) must let `sync`
    // finish instead of demanding deletion as a collision sidecar.
    lab.write(&w1, "d~1234567", "resolved-t\n");
    let synced = lab.run(&w1, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(synced.code, 0, "sync failed: {} {}", synced.out, synced.err);
    assert_eq!(synced.json["unresolved"], json!([]), "{}", synced.out);

    // HEAD's Aigit-Catch-Up commit must NOT have pulled `UNCOMMITTED-5` into `d/inside.txt`.
    let head_inside = lab.git(&w1, &["show", "HEAD:d/inside.txt"]);
    assert!(
        !head_inside.contains("UNCOMMITTED-5"),
        "uncommitted edit leaked into HEAD:\n{head_inside}"
    );
    assert!(
        head_inside.contains("peer-1"),
        "cleanly merged peer line lost from HEAD:\n{head_inside}"
    );
    assert_eq!(lab.line(&w1, "d/inside.txt", 5), "UNCOMMITTED-5");
}

/// X16 (`commit_base` / `keep_clean_paths`): following an own landing whose
/// `v_head` conflicts with `fork` on legitimate `d~1234567` must still keep
/// cleanly merged `d/inside.txt` in `commit_base`, never pulling uncommitted
/// edits on `d/inside.txt` into the `Aigit-Catch-Up` commit.
#[test]
fn x16_commit_base_does_not_revert_unrelated_dir_for_tilde_hex_file() {
    let lab = Lab::new("x16-commit-base");
    let repo = lab.repo();
    lab.write(&repo, "d/inside.txt", "1\n2\n3\n4\n5\n");
    lab.write(&repo, "d~1234567", "t0\n");
    commit_all(&lab, &repo, "init d and tilde");
    lab.quiet(&repo, &["status", "--no-plugins"]);

    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));
    lab.no_follow();

    // w1 commits H1 editing both `d/inside.txt` line 2 (`w1-v1`) and `d~1234567`
    // (`h1-only-t`), then resets `d~1234567` uncommitted back to `t0` before
    // publishing `v1`. That way kernel `effective_base` (which uses `v1`'s tree)
    // is clean against `P1`, while `Target::commit_base` (which uses `H1`'s tree)
    // hits the `d~1234567` conflict and runs `resolution::keep_clean_paths`.
    lab.set_line(&w1, "d/inside.txt", 2, "w1-v1");
    lab.write(&w1, "d~1234567", "h1-only-t\n");
    commit_all(&lab, &w1, "w1 H1");
    lab.write(&w1, "d~1234567", "t0\n");
    let pub1 = lab.quiet(&w1, &["publish"]);
    let change = pub1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = pub1["published"].as_str().unwrap().to_string();

    // Peer lands P1 touching `d~1234567`.
    lab.write(&peer, "d~1234567", "peer-t\n");
    lab.quiet(&peer, &["land", "-m", "P1", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);

    // w1 syncs onto P1 (creating Aigit-Catch-Up commit H2 on fork=P1).
    lab.ok(&w1, &["merge"]);
    lab.write(&w1, "d~1234567", "peer-t\n");
    lab.ok(&w1, &["sync"]);

    // Enqueue w1's earlier v1 (based on M0, head H1, clean on `d~1234567`) to land as L1 on P1.
    let enq = lab.request(json!({"op": "enqueue", "change": change, "version": v1}));
    assert_eq!(enq.json["state"], "landed", "{} {}", enq.out, enq.err);

    // w1 commits H3 changing `d/inside.txt` line 2 to `w1-h3` and keeps an
    // uncommitted edit on `d/inside.txt` line 2 (`UNCOMMITTED-2`).
    lab.set_line(&w1, "d/inside.txt", 2, "w1-h3");
    commit_all(&lab, &w1, "w1 H3");
    lab.set_line(&w1, "d/inside.txt", 2, "UNCOMMITTED-2");

    let synced = lab.run(&w1, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(synced.code, 0, "sync failed: {} {}", synced.out, synced.err);
    let head_inside = lab.git(&w1, &["show", "HEAD:d/inside.txt"]);
    assert!(
        !head_inside.contains("UNCOMMITTED-2"),
        "commit_base bug leaked uncommitted edit into HEAD:\n{head_inside}"
    );
    assert!(
        head_inside.contains("w1-h3"),
        "committed edit lost from HEAD:\n{head_inside}"
    );
    assert_eq!(lab.line(&w1, "d/inside.txt", 2), "UNCOMMITTED-2");
}

/// X16 (sidecar `_0` suffix): when a pre-existing `d~<oid>` collides with git's
/// primary relocated name, `merge-ort` produces `d~<oid>_0`; a genuine sidecar
/// with `_0` must still be recognized as unresolved until removed.
#[test]
fn x16_genuine_sidecar_with_underscore_zero_is_still_tracked() {
    let lab = Lab::new("x16-sidecar-zero");
    let repo = lab.repo();
    lab.no_follow();
    let (w1, peer) = (lab.connect("w1"), lab.connect("peer"));

    // Peer creates file `d` and lands M1.
    lab.write(&peer, "d", "peer-file-d\n");
    lab.quiet(&peer, &["land", "-m", "peer file d", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    let m1 = lab.main();
    let m1_tree = lab.git(&repo, &["rev-parse", &format!("{m1}^{{tree}}")]);

    // w1 creates dir `d/in.txt` AND a pre-existing file literally named `d~<m1_tree>`
    // so `merge-ort` relocates peer's file `d` to `d~<m1_tree>_0`!
    lab.write(&w1, "d/in.txt", "dir-file\n");
    let preexisting = format!("d~{m1_tree}");
    lab.write(&w1, &preexisting, "preexisting\n");
    commit_all(&lab, &w1, "w1 dir d plus colliding name");

    let merged = lab.ok(&w1, &["merge"]);
    let unresolved = merged["unresolved"].as_array().unwrap();
    let sidecar = format!("{preexisting}_0");
    assert!(
        unresolved
            .iter()
            .any(|v| v.as_str() == Some(sidecar.as_str())),
        "expected sidecar {sidecar} in unresolved: {merged}"
    );

    // While sidecar exists, `sync` must refuse as unresolved; removing sidecar unblocks it.
    let blocked = lab.run(&w1, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(blocked.code, 1, "{} {}", blocked.out, blocked.err);
    assert_eq!(blocked.json["error"], "unresolved", "{}", blocked.out);
    fs::remove_file(w1.join(&sidecar)).unwrap();
    let synced = lab.run(&w1, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(synced.code, 0, "{} {}", synced.out, synced.err);
    assert_eq!(lab.read(&w1, &preexisting), "preexisting\n");
    assert_eq!(lab.read(&w1, "d/in.txt"), "dir-file\n");
}

/// X17: a pre-existing untouched non-UTF-8 file inside directory `d/` must not
/// cause `resolution::entry_edit` (`resolved_tree` and `keep_clean_paths`) to
/// fail with `error: "path"` when resolving a UTF-8 file/dir collision on `d`.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn x17_untouched_non_utf8_in_dir_does_not_fail_file_dir_resolution() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let lab = Lab::new("x17-non-utf8-dir");
    let repo = lab.repo();
    lab.no_follow();
    let w1 = lab.connect("w1");

    // w1 commits H1 adding UTF-8 file `d` + editing `f.txt`, then removes `d`
    // uncommitted before publishing `v1` (so `v1` only touches `f.txt` while
    // `H1` has file `d`, forcing `Target::commit_base` -> `keep_clean_paths`
    // on `(M0, H1[file d], P1[dir d/bad\xffname])` while `d/bad\xffname` itself
    // stays completely untouched on disk and on trunk).
    lab.write(&w1, "d", "file-d-h1\n");
    lab.set_line(&w1, "f.txt", 2, "w1-f2");
    commit_all(&lab, &w1, "w1 H1 adds file d");
    let h1 = head(&lab, &w1);
    fs::remove_file(w1.join("d")).unwrap();
    let pub1 = lab.quiet(&w1, &["publish"]);
    let change = pub1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = pub1["published"].as_str().unwrap().to_string();

    // Main receives P1 (ordinary git commit adding directory `d/bad\xffname`).
    fs::create_dir_all(repo.join("d")).unwrap();
    let bad_name = OsStr::from_bytes(b"bad\xffname");
    fs::write(repo.join("d").join(bad_name), b"raw-bytes\n").unwrap();
    commit_all(&lab, &repo, "P1 adds dir d with non-utf8");
    let p1 = head(&lab, &repo);
    lab.quiet(&repo, &["status", "--no-plugins"]);
    assert_eq!(lab.main(), p1);

    // Move w1 onto a merge of H1 + P1 keeping P1's untouched `d/bad\xffname`
    // (fork = P1). Then land w1's `v1` onto P1 -> L1 (L1 still keeps `d/bad\xffname`!).
    let p1_tree = lab.git(&w1, &["rev-parse", &format!("{p1}^{{tree}}")]);
    let merged_h2 = lab.git(
        &w1,
        &[
            "commit-tree",
            &p1_tree,
            "-p",
            &h1,
            "-p",
            &p1,
            "-m",
            "merge P1",
        ],
    );
    lab.git(&w1, &["checkout", "-q", "-B", "aigit/w1", &merged_h2]);
    let enq = lab.request(json!({"op": "enqueue", "change": change, "version": v1}));
    assert_eq!(enq.json["state"], "landed", "{} {}", enq.out, enq.err);

    // w1 commits a UTF-8 edit on `g.txt` (never touching `d/bad\xffname`) and
    // runs `sync` -> `Target::commit_base` runs `keep_clean_paths` -> `entry_edit`
    // on `P1`'s `d/` containing `bad\xffname`. Must succeed without `error: "path"`.
    lab.write(&w1, "g.txt", "w1-g\n");
    commit_all(&lab, &w1, "w1 utf8 edit on g.txt");
    let synced = lab.run(&w1, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(
        synced.code, 0,
        "keep_clean_paths failed on untouched non-utf8 dir: {} {}",
        synced.out, synced.err
    );
    assert!(w1.join("d").join(bad_name).is_file());
}
