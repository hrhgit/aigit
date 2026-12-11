//! A change that lands part of its work and goes on: what is left is
//! measured from its base with the landed part on it, whatever main the
//! directory caught up with in between (docs/core/acceptance/README.md #8, #147;
//! docs/core/merge.md).
mod common;

use common::{Lab, MAIN};
use serde_json::json;
use std::path::{Path, PathBuf};

fn publish(lab: &Lab, dir: &Path) -> String {
    let r = lab.quiet(dir, &["publish"]);
    r["published"].as_str().unwrap().to_string()
}

/// Ask for one exact version to land, the way a plugin does, and land it.
/// Nothing is brought into the directories meanwhile: the one the change is
/// made in is at work.
fn land_version(lab: &Lab, change: &str, version: &str) {
    lab.no_follow();
    let r = lab.request(json!({"op": "enqueue", "change": change, "version": version}));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(lab.ok(&lab.repo(), &["queue", "run"])["running"], false);
    let landed = lab.ok(&lab.repo(), &["show", change])["landed"].clone();
    let landed = landed.as_array().unwrap();
    assert!(landed.iter().any(|l| l["version"] == version), "{landed:?}");
}

/// b has a version (h.txt) based on the first main; then another directory
/// changes g.txt and lands it, and b catches up with that if `follow`.
fn start(lab: &Lab, follow: bool) -> (PathBuf, String, String) {
    if !follow {
        lab.no_follow();
    }
    let b = lab.connect("b");
    lab.write(&b, "h.txt", "h one\n");
    let v1 = publish(lab, &b);
    let change = lab.change(&b);
    let a = lab.connect("a");
    lab.write(&a, "g.txt", "g from a\n");
    assert_eq!(lab.ok(&a, &["land"])["entry"]["state"], "landed");
    lab.settle();
    let caught_up = lab.read(&b, "g.txt") == "g from a\n";
    assert_eq!(caught_up, follow);
    (b, change, v1)
}

/// What b has now is in conflict with nothing, and never was.
fn no_conflict(lab: &Lab, b: &Path, change: &str) {
    let found = lab.ok(b, &["status"])["status"]["conflicts"].clone();
    assert!(found.as_array().unwrap().is_empty(), "{found}");
    assert_eq!(lab.count("conflict_found", Some(change)), 0);
}

/// b edits g.txt where main changed it before b caught up, then catches up
/// with main and lands the rest.
fn edit_g_and_land(lab: &Lab, b: &Path, change: &str) {
    lab.write(b, "g.txt", "g from a\nand b\n");
    publish(lab, b);
    no_conflict(lab, b, change);
    let synced = lab.ok(b, &["sync"]);
    assert_eq!(synced["status"]["conflicts"], json!([]), "{synced}");
    assert_eq!(lab.read(b, "g.txt"), "g from a\nand b\n");
    assert_eq!(lab.read(b, "h.txt"), "h one\n");
    assert_eq!(lab.ok(b, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.on_main("g.txt"), "g from a\nand b");
    assert_eq!(lab.on_main("h.txt"), "h one");
    assert_eq!(lab.count("conflict_found", Some(change)), 0);
}

// 147. 目录跟上主干之后，再落这个改动较早的一版（基于旧主干）：剩下的改动从“目录现在的
// 基线加上已落的那一版”算起，跟上主干时带来的变化不算这个改动的，之后在那些文件上接着改
// 不和主干冲突。
#[test]
fn landing_an_older_version_after_catching_up() {
    let lab = Lab::new("older");
    let (b, change, v1) = start(&lab, true);
    lab.write(&b, "x.txt", "x\n");
    publish(&lab, &b);
    land_version(&lab, &change, &v1);
    assert_eq!(lab.on_main("h.txt"), "h one");
    let x = format!("{MAIN}:x.txt");
    let (code, _) = lab.git_code(&lab.repo(), &["cat-file", "-e", &x]);
    assert_ne!(code, 0, "only the version asked for landed");
    edit_g_and_land(&lab, &b, &change);
    assert_eq!(lab.on_main("x.txt"), "x");
}

// 147. 跟上主干之后落的是最新的一版：同样。
#[test]
fn landing_the_latest_version_after_catching_up() {
    let lab = Lab::new("latest");
    let (b, change, _) = start(&lab, true);
    lab.write(&b, "x.txt", "x\n");
    let v2 = publish(&lab, &b);
    land_version(&lab, &change, &v2);
    assert_eq!(lab.on_main("x.txt"), "x");
    edit_g_and_land(&lab, &b, &change);
}

// 8. 落之前没有并入主干：剩下的改动从已落的那一版算起，在同一处接着改不冲突；之后并入主干
// 再改主干改过的文件，也不冲突。
#[test]
fn landing_before_catching_up() {
    let lab = Lab::new("behind");
    let (b, change, v1) = start(&lab, false);
    land_version(&lab, &change, &v1);
    lab.write(&b, "h.txt", "h one\nh two\n");
    publish(&lab, &b);
    no_conflict(&lab, &b, &change);
    let synced = lab.ok(&b, &["sync"]);
    assert_eq!(synced["status"]["conflicts"], json!([]), "{synced}");
    assert_eq!(lab.read(&b, "g.txt"), "g from a\n");
    lab.write(&b, "g.txt", "g from a\nand b\n");
    publish(&lab, &b);
    no_conflict(&lab, &b, &change);
    assert_eq!(lab.ok(&b, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.on_main("h.txt"), "h one\nh two");
    assert_eq!(lab.on_main("g.txt"), "g from a\nand b");
}

// 147. 跟上主干、落了较早的一版之后又落一次（基于跟上之后的主干）：之后接着改同一处，
// 剩下的从后一次落的那一版算起，不冲突。
#[test]
fn landing_again_after_catching_up() {
    let lab = Lab::new("again");
    let (b, change, v1) = start(&lab, true);
    land_version(&lab, &change, &v1);
    lab.write(&b, "g.txt", "g from a\nand b\n");
    let v2 = publish(&lab, &b);
    no_conflict(&lab, &b, &change);
    land_version(&lab, &change, &v2);
    assert_eq!(lab.on_main("g.txt"), "g from a\nand b");

    lab.write(&b, "g.txt", "g from a\nand b\nand b again\n");
    lab.write(&b, "h.txt", "h one\nh two\n");
    publish(&lab, &b);
    no_conflict(&lab, &b, &change);
    assert_eq!(lab.ok(&b, &["land"])["entry"]["state"], "landed");
    assert_eq!(lab.on_main("g.txt"), "g from a\nand b\nand b again");
    assert_eq!(lab.on_main("h.txt"), "h one\nh two");
    assert_eq!(lab.count("conflict_found", Some(&change)), 0);
}
