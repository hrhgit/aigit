//! One unreadable version, and another pair that can still be compared.
use super::*;
use serde_json::json;
use std::fs;

fn conflicts(lab: &Lab, change: &str, incomplete: bool) -> Value {
    let r = lab.request(json!({"op":"changes","ids":[change],"with":["conflicts"]}));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.json.get("warnings").is_some(), incomplete, "{}", r.out);
    let row = &r.json["changes"][0];
    let paths = &row["conflicts"];
    assert_eq!(
        row["conflict_count"],
        paths.as_array().unwrap().len(),
        "{}",
        r.out
    );
    paths.clone()
}

fn stale(lab: &Lab) -> i64 {
    rusqlite::Connection::open(lab.data().join("state.db"))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM stale", [], |r| r.get(0))
        .unwrap()
}

fn hide_tree(lab: &Lab, version: &str) -> impl FnOnce() + use<> {
    let id = lab.git(&lab.repo(), &["rev-parse", &format!("{version}^{{tree}}")]);
    let path = lab
        .repo()
        .join(".git/objects")
        .join(&id[..2])
        .join(&id[2..]);
    let saved = lab.root.join("saved-tree");
    fs::rename(&path, &saved).unwrap();
    move || fs::rename(saved, path).unwrap()
}

#[test]
fn a_failed_pair_does_not_lose_other_advice_or_its_retry() {
    let (lab, repo, base) = seeded("retry-pair", &[("f", "base\n"), ("g", "base\n")]);
    let first = make_commit(&lab, &repo, &base, C1, &[("f", Some("one\n"))]);
    let other = make_commit(&lab, &repo, &base, C2, &[("f", Some("two\n"))]);
    let third = make_commit(&lab, &repo, &base, C3, &[("g", Some("three\n"))]);
    publish_raw(&lab, C1, &first);
    publish_raw(&lab, C2, &other);
    publish_raw(&lab, C3, &third);
    assert_eq!(conflicts(&lab, C1, false)[0]["with"], C2);

    // The diffs are cached. Git now fails to merge with C2, but C1/C3
    // must still be reported and the new version must stay published.
    let next = make_commit(
        &lab,
        &repo,
        &base,
        C1,
        &[("f", Some("other\n")), ("g", Some("also\n"))],
    );
    let restore = hide_tree(&lab, &other);
    let r = publish_raw(&lab, C1, &next);
    assert!(r.get("warnings").is_some(), "{r}");
    assert!(stale(&lab) > 0);
    let current = conflicts(&lab, C1, true);
    assert_eq!(current.as_array().unwrap().len(), 1, "{current}");
    assert_eq!(current[0]["with"], C3);
    assert_eq!(conflicts(&lab, C2, true), json!([]));
    restore();
    assert_eq!(conflicts(&lab, C1, false).as_array().unwrap().len(), 2);
    assert_eq!(stale(&lab), 0);
    assert_eq!(lab.count("conflict_found", Some(C1)), 2);
    assert_eq!(lab.count("conflict_cleared", Some(C2)), 0);
}

#[test]
fn rule_change_while_a_pair_is_unreadable_waits_to_announce_the_clear() {
    let (lab, repo, base) = seeded("retry-rules", &[("f", "base\n")]);
    let a = make_commit(&lab, &repo, &base, C1, &[("f", Some("one\n"))]);
    let b = make_commit(&lab, &repo, &base, C2, &[("f", Some("two\n"))]);
    publish_raw(&lab, C1, &a);
    publish_raw(&lab, C2, &b);
    assert_eq!(conflicts(&lab, C1, false)[0]["with"], C2);
    let restore = hide_tree(&lab, &b);
    fs::write(repo.join(".git/info/attributes"), "f merge=union\n").unwrap();
    assert_eq!(conflicts(&lab, C1, true), json!([]));
    assert_eq!(conflicts(&lab, C2, true), json!([]));
    assert!(stale(&lab) > 0);
    assert_eq!(lab.count("conflict_cleared", Some(C1)), 0);
    restore();
    assert_eq!(conflicts(&lab, C1, false), json!([]));
    assert_eq!(conflicts(&lab, C2, false), json!([]));
    assert_eq!(lab.count("conflict_cleared", Some(C1)), 1);
    assert_eq!(stale(&lab), 0);
}

// A late, failed comparison must not withdraw the result published by a
// newer version. Controlled overlap via a real second publisher (#111).
#[test]
fn a_late_failure_cannot_hide_a_newer_comparison() {
    let (lab, repo, base) = seeded("retry-newer", &[("f", "base\n")]);
    let old = make_commit(&lab, &repo, &base, C2, &[("f", Some("first\n"))]);
    let new = make_commit(&lab, &repo, &base, C2, &[("f", Some("second\n"))]);
    let ours = make_commit(&lab, &repo, &base, C1, &[("f", Some("ours\n"))]);
    publish_raw(&lab, C2, &old);
    let restore = hide_tree(&lab, &old);
    let gate = lab.root.join("paused");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("refresh_before_write={}", gate.display());
    let req = json!({"protocol":2,"op":"publish","change":C1,"commit":ours}).to_string();
    let late = std::thread::scope(|s| {
        let h = s.spawn(|| {
            lab.run(
                &repo,
                &["request"],
                &[("AIGIT_TEST_PAUSE", &pause)],
                Some(&req),
            )
        });
        lab.wait_until("failed comparison before writeback", || {
            gate.join("reached").exists() || h.is_finished()
        });
        assert!(gate.join("reached").exists());
        restore();
        let r = lab.request(json!({"op":"publish","change":C2,"commit":new}));
        fs::write(gate.join("go"), "").unwrap();
        assert_eq!(r.code, 0, "{}", r.out);
        assert_eq!(r.json["conflict_count"], 1, "{}", r.out);
        h.join().unwrap()
    });
    assert_eq!(late.code, 0, "{}", late.out);
    assert_eq!(late.json["conflict_count"], 1, "{}", late.out);
    assert!(late.json.get("warnings").is_none(), "{}", late.out);
    assert_eq!(stale(&lab), 0);
    assert_eq!(lab.count("conflict_found", Some(C1)), 1);
}
