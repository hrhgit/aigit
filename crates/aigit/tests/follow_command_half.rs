//! `aigit.followCommand` that wrote only part of main into a directory, or
//! was cut short, or whose directory switched branch before anyone looked
//! (docs/plugins/follow.md "做没做完，看文件"). Until the files prove the
//! write complete, or nothing written, the `following` record stays: main's
//! content in those files is never published as this directory's own edit,
//! and `aigit sync` brings the rest of main in.
mod common;
mod follow_command_support;

use common::{Lab, Run};
use follow_command_support::{Setup, calls, head, land, set_mode, setup, state, version_paths};
use serde_json::json;
use std::fs;
use std::path::Path;

/// Main lands line 2 of `f.txt` and a new `g.txt`; `w2`'s program runs in `mode`.
fn half_landed(name: &str, mode: &str) -> (Setup, String) {
    let s = setup(name, None);
    set_mode(&s.lab, mode);
    let start = s.lab.main();
    s.lab.set_line(&s.w1, "f.txt", 2, "two");
    s.lab.write(&s.w1, "g.txt", "g2\n");
    land(&s.lab, &s.w1);
    (s, start)
}

/// The same landing, but the command that ran the program dies right after it.
fn killed_after(name: &str, mode: &str) -> (Setup, String) {
    let s = setup(name, None);
    set_mode(&s.lab, mode);
    let start = s.lab.main();
    s.lab.set_line(&s.w1, "f.txt", 2, "two");
    s.lab.write(&s.w1, "g.txt", "g2\n");
    assert!(s.lab.quiet(&s.w1, &["land", "--no-wait"])["entry"].is_object());
    let run = s.lab.run(
        &s.lab.repo(),
        &["queue", "run"],
        &[("AIGIT_FAILPOINT", "follow_ran")],
        None,
    );
    assert_eq!(run.code, 86, "{} {}", run.out, run.err);
    (s, start)
}

/// `publish` must not take main's half-written content as this directory's own.
fn refused(lab: &Lab, dir: &Path) -> Run {
    let r = lab.run(dir, &["publish"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_ne!(r.code, 0, "publish must wait: {} {}", r.out, r.err);
    assert_eq!(r.json["error"], "stale_follow", "{}", r.out);
    let message = r.json["message"].as_str().unwrap_or_default();
    assert!(message.contains("aigit sync"), "one way out: {message}");
    r
}

fn kept(lab: &Lab, dir: &Path) -> serde_json::Value {
    let st = state(dir, lab);
    assert!(st["following"].is_object(), "record kept: {st}");
    st["following"].clone()
}

#[test]
fn half_written_then_failed_waits_for_sync_and_publishes_only_its_own() {
    let (Setup { lab, w2, .. }, start) = half_landed("fch-exit", "half");
    assert_eq!(head(&lab, &w2), start);
    assert_eq!(lab.line(&w2, "f.txt", 2), "two", "the first half");
    assert_eq!(lab.read(&w2, "g.txt"), "g\n");
    let run = kept(&lab, &w2);
    assert_eq!(run["main"], lab.main().as_str());
    assert_eq!(run["paths"], json!(["f.txt", "g.txt"]), "{run}");
    lab.write(&w2, "mine.txt", "mine\n");
    for _ in 0..2 {
        refused(&lab, &w2);
    }
    kept(&lab, &w2);

    let synced = lab.quiet(&w2, &["sync"]);
    assert_eq!(head(&lab, &w2), lab.main(), "{synced}");
    assert_eq!(lab.read(&w2, "g.txt"), "g2\n");
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert!(state(&w2, &lab).get("following").is_none());
    let version = synced["published"].as_str().expect("published");
    assert_eq!(version_paths(&lab, &w2, version), ["mine.txt"]);
    let again = lab.quiet(&w2, &["sync"]);
    assert_eq!(again["published"], serde_json::Value::Null, "{again}");
    assert_eq!(head(&lab, &w2), lab.main());
}

#[test]
fn said_done_but_half_written_is_asked_again_with_the_same_input() {
    let (Setup { lab, w1, w2 }, start) = half_landed("fch-saidyes", "halfok");
    let m1 = lab.main();
    assert_eq!(head(&lab, &w2), start);
    kept(&lab, &w2);
    let st = lab.quiet(&w2, &["status"]);
    let why = st["catch_up_error"].as_str().unwrap_or_default();
    assert!(
        why.contains("这次不算并上") && why.contains("aigit sync"),
        "{st}"
    );
    refused(&lab, &w2);

    set_mode(&lab, "ok");
    lab.write(&w1, "h.txt", "h\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.read(&w2, "g.txt"), "g2\n");
    assert_eq!(lab.read(&w2, "h.txt"), "h\n");
    assert_eq!(lab.status(&w2), "");
    assert!(state(&w2, &lab).get("following").is_none());
    let told = calls(&lab);
    assert_eq!(told.len(), 3, "{told:?}");
    assert_eq!(told[1]["new_main"], m1.as_str(), "the same input again");
    assert_eq!(told[1]["paths"], json!(["f.txt", "g.txt"]));
    assert_eq!(told[2]["paths"], json!(["h.txt"]));
}

/// Every file written, yet the program said no: its other work (a CoW
/// lower, say) is not proven, so HEAD stays and it is asked again.
#[test]
fn written_in_full_but_failed_is_not_finished_on_the_files() {
    let (Setup { lab, w1, w2 }, start) = half_landed("fch-allno", "allno");
    assert_eq!(lab.read(&w2, "g.txt"), "g2\n");
    assert_eq!(head(&lab, &w2), start);
    kept(&lab, &w2);
    refused(&lab, &w2);

    set_mode(&lab, "ok");
    lab.write(&w1, "h.txt", "h\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(calls(&lab).len(), 3);
    assert!(state(&w2, &lab).get("following").is_none());
}

#[test]
fn killed_after_a_half_write_recovers_once_and_again_harmlessly() {
    let (Setup { lab, w2, .. }, start) = killed_after("fch-kill", "half");
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(head(&lab, &w2), start);
    assert_eq!(
        lab.quiet(&w2, &["status"])["following"],
        lab.main().as_str()
    );
    for _ in 0..2 {
        refused(&lab, &w2);
        kept(&lab, &w2);
    }
    for _ in 0..2 {
        let synced = lab.quiet(&w2, &["sync"]);
        assert_eq!(head(&lab, &w2), lab.main(), "{synced}");
        assert_eq!(synced["published"], serde_json::Value::Null, "{synced}");
        assert!(state(&w2, &lab).get("following").is_none());
    }
    assert_eq!(lab.read(&w2, "g.txt"), "g2\n");
    assert_eq!(lab.status(&w2), "");
}

#[test]
fn switched_branch_after_a_half_write_keeps_the_record_until_sync() {
    let (Setup { lab, w2, .. }, start) = half_landed("fch-switch", "half");
    let original = lab.branch(&w2);
    let short = original.strip_prefix("refs/heads/").unwrap().to_string();
    lab.git(&w2, &["switch", "-q", "-c", "topic"]);
    for _ in 0..2 {
        let r = refused(&lab, &w2);
        let message = r.json["message"].as_str().unwrap();
        assert!(
            message.contains(&short) && message.contains("f.txt"),
            "{message}"
        );
    }
    let run = kept(&lab, &w2);
    assert_eq!(run["branch"], original.as_str());
    assert_eq!(run["head"], start.as_str());
    assert_eq!(lab.git(&w2, &["rev-parse", "refs/heads/topic"]), start);

    lab.git(&w2, &["switch", "-q", &short]);
    lab.quiet(&w2, &["sync"]);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.read(&w2, "g.txt"), "g2\n");
    assert!(state(&w2, &lab).get("following").is_none());
    assert_eq!(lab.status(&w2), "");
}

/// Control: the program wrote nothing at all. The record can go, the
/// directory's own edit publishes normally, and following is tried again.
#[test]
fn nothing_written_drops_the_record_and_retries_safely() {
    let (Setup { lab, w2, .. }, start) = killed_after("fch-none", "no");
    kept(&lab, &w2);
    assert_eq!(lab.line(&w2, "f.txt", 2), "2");
    lab.write(&w2, "mine.txt", "mine\n");
    let published = lab.quiet(&w2, &["publish"]);
    let version = published["published"].as_str().expect("published");
    assert_eq!(version_paths(&lab, &w2, version), ["mine.txt"]);
    assert_eq!(lab.git(&w2, &["rev-parse", &format!("{version}^")]), start);
    assert!(state(&w2, &lab).get("following").is_none());

    lab.quiet(&w2, &["sync"]);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.read(&w2, "mine.txt"), "mine\n");
}

#[test]
fn later_edits_and_staged_files_survive_the_recovery() {
    let (Setup { lab, w1, w2 }, start) = half_landed("fch-later", "half");
    lab.set_line(&w2, "f.txt", 9, "mine9");
    lab.write(&w2, "staged.txt", "staged\n");
    lab.git(&w2, &["add", "staged.txt"]);
    refused(&lab, &w2);

    // The half-written file changed since: the program is not asked to
    // write it over again.
    set_mode(&lab, "ok");
    lab.write(&w1, "h.txt", "h\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start);
    assert_eq!(calls(&lab).len(), 1);
    assert_eq!(lab.line(&w2, "f.txt", 9), "mine9");
    kept(&lab, &w2);

    let synced = lab.quiet(&w2, &["sync"]);
    assert_eq!(head(&lab, &w2), lab.main(), "{synced}");
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.line(&w2, "f.txt", 9), "mine9");
    assert_eq!(lab.read(&w2, "h.txt"), "h\n");
    let staged = lab.git(&w2, &["diff", "--cached", "--name-only"]);
    assert_eq!(staged, "staged.txt");
    assert!(state(&w2, &lab).get("following").is_none());
    let version = synced["published"].as_str().expect("published");
    assert_eq!(version_paths(&lab, &w2, version), ["f.txt", "staged.txt"]);
    let diff = lab.git(
        &w2,
        &["diff", &format!("{version}^"), version, "--", "f.txt"],
    );
    assert!(diff.contains("+mine9") && !diff.contains("+two"), "{diff}");
}

/// A record written before `paths` existed is still checked against the
/// files, and finished when they are complete.
#[test]
fn a_record_without_paths_is_still_settled() {
    let (Setup { lab, w2, .. }, _) = killed_after("fch-old", "ok");
    let gitdir = lab.git(&w2, &["rev-parse", "--absolute-git-dir"]);
    let file = Path::new(&gitdir).join("aigit-work.json");
    let mut st: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    st["following"].as_object_mut().unwrap().remove("paths");
    fs::write(&file, serde_json::to_vec_pretty(&st).unwrap()).unwrap();
    let published = lab.quiet(&w2, &["publish"]);
    assert_eq!(head(&lab, &w2), lab.main(), "{published}");
    assert!(state(&w2, &lab).get("following").is_none());
    assert_eq!(lab.status(&w2), "");
}
