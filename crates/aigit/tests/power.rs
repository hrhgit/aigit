//! Recovery after a power cut that loses recent center writes or interrupts
//! a work directory's state update.

use crate::common::{
    Lab, helper_version, native_clear_durable_events as clear_durable,
    native_delete_change as delete_change, native_delete_versions as delete_versions,
    native_durable_events as durable, native_event_max as event_max,
    native_event_seq_for_entry as event_seq_for_entry,
};
use serde_json::json;
use std::fs;
use std::path::Path;

// after_main has advanced Git AND published the settlement frame, but has
// not replied. Lose part of that frame, leaving the real queue entry intact.
#[test]
fn torn_settlement_is_recovered_from_main_once_then_the_next_version_lands() {
    let lab = Lab::new("power-settlement");
    lab.no_follow();
    lab.hook("cat > /dev/null; exit 0");
    let (work, change, queued) = crate::common::queued(&lab, "w", 2, "first");
    let id = queued["entry"].as_i64().unwrap();
    let issued = lab.events();
    let parent = lab.main();
    fs::remove_file(lab.data().join("hooks/pre-land")).unwrap();
    let died = lab.run(
        &lab.repo(),
        &["request"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "after_main")],
        Some(&json!({"op":"queue", "protocol":2}).to_string()),
    );
    assert_eq!(died.code, 86, "{} {}", died.out, died.err);
    let commit = lab.main();
    assert_ne!(commit, parent);
    assert_eq!(lab.main_line("f.txt", 2), "first");

    let path = lab.data().join("state.db");
    let mut bytes = fs::read(&path).unwrap();
    let end = u64::from_ne_bytes(bytes[8..16].try_into().unwrap()) as usize;
    let synced = u64::from_ne_bytes(bytes[24..32].try_into().unwrap()) as usize;
    assert!(end > synced);
    bytes[4096 + end - 1] ^= 1;
    fs::write(&path, bytes).unwrap();
    let recovered = lab.request(json!({"op":"changes","ids":[change],"with":["landings"]}));
    assert_eq!(recovered.code, 0, "{} {}", recovered.out, recovered.err);
    assert!(recovered.err.contains("state.db"), "{}", recovered.err);
    let row = &recovered.json["changes"][0];
    assert_eq!(row["latest_landed"], true, "{row}");
    assert_eq!(row["landing_count"], 1);
    assert_eq!(row["landings"][0]["main_commit"], commit);
    assert_eq!(row["landings"][0]["version"], queued["version"]);
    assert_eq!(lab.entry(id)["state"], "landed");
    assert_eq!(lab.commits_on_main(), 2);
    assert!(lab.events().starts_with(&issued));
    assert_eq!(lab.count("landed", Some(&change)), 1);

    lab.set_line(&work, "f.txt", 3, "second");
    let next = lab.quiet(&work, &["land"]);
    assert!(crate::common::landed(&next), "{next}");
    assert!(next["entry"]["entry"].as_i64().unwrap() > id);
    assert_eq!(lab.commits_on_main(), 3);
    assert_eq!(lab.main_line("f.txt", 2), "first");
    assert_eq!(lab.main_line("f.txt", 3), "second");
    assert_eq!(
        lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main^"]),
        commit
    );
}

fn versions(lab: &Lab, change: &str) -> Vec<String> {
    let r = lab.request(json!({"op": "changes", "ids": [change], "with": ["versions"]}));
    let all = r.json["changes"][0]["versions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    all.iter()
        .map(|v| v["commit"].as_str().unwrap_or("").to_string())
        .collect()
}

/// A work directory with two versions recorded: line 2, then line 3.
fn two_versions(lab: &Lab) -> (std::path::PathBuf, String, Vec<String>) {
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    lab.set_line(&w, "f.txt", 3, "three");
    lab.ok(&w, &["publish"]);
    let change = lab.change(&w);
    let had = versions(lab, &change);
    assert_eq!(had.len(), 2);
    (w, change, had)
}

fn shows(lab: &Lab, version: &str, line: &str) -> bool {
    let text = lab.git(&lab.repo(), &["show", &format!("{version}:f.txt")]);
    text.lines().any(|l| l == line)
}

// 断电丢了中心最近记下的那一版，工作目录里还记着它：不把中心剩下的旧版当成别人发的新版并进文件
// （那样文件会退回去），而是从中心有的那一版接着，把现在的文件再记一次。
#[test]
fn a_version_the_center_lost_is_recorded_again() {
    let lab = Lab::new("lost-version");
    let (w, change, had) = two_versions(&lab);
    delete_versions(&lab, Some(&had[1]), None);

    let r = lab.ok(&w, &["sync"]);
    assert_eq!(lab.read(&w, "f.txt").lines().nth(2), Some("three"), "{r}");
    let now = versions(&lab, &change);
    assert_eq!(now.len(), 2, "{now:?}");
    assert_eq!(now[0], had[0]);
    assert!(shows(&lab, &now[1], "three"), "the files as they are");
}

// 同样的事，这回是只记版本的 aigit publish，文件也又改过了。
#[test]
fn a_version_the_center_lost_is_recorded_again_by_publish() {
    let lab = Lab::new("lost-version-publish");
    let (w, change, had) = two_versions(&lab);
    delete_versions(&lab, Some(&had[1]), None);

    lab.set_line(&w, "f.txt", 4, "four");
    lab.ok(&w, &["publish"]);
    let now = versions(&lab, &change);
    assert_eq!(now.len(), 2, "{now:?}");
    assert!(shows(&lab, &now[1], "three") && shows(&lab, &now[1], "four"));
}

// 中心连这个改动都丢了：用同一个改动号重新记。
#[test]
fn a_change_the_center_lost_is_recorded_again() {
    let lab = Lab::new("lost-change");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    let change = lab.change(&w);
    delete_versions(&lab, None, Some(&change));
    delete_change(&lab, &change);

    lab.ok(&w, &["sync"]);
    assert_eq!(lab.change(&w), change);
    let now = versions(&lab, &change);
    assert_eq!(now.len(), 1, "{now:?}");
    assert!(shows(&lab, &now[0], "two"));
}

// 工作目录自己记事的文件读不了（断电时写了一半）：不当成新目录另起一个改动，接着做原来那个；
// 读不了的文件改个名留着。
#[test]
fn a_state_file_cut_short_keeps_its_change() {
    let lab = Lab::new("state-cut");
    let (w, change, _) = two_versions(&lab);
    let gitdir = lab.git(&w, &["rev-parse", "--absolute-git-dir"]);
    let file = Path::new(&gitdir).join("aigit-work.json");
    fs::write(&file, "{\"change\": \"").unwrap();

    let r = lab.run(&w, &["status"], &[], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(r.err.contains("aigit-work.json"), "said so: {}", r.err);
    assert_eq!(
        r.json["status"]["change"]["id"],
        change.as_str(),
        "{}",
        r.out
    );
    // X22: `status` reports corrupt `aigit-work.json` without renaming it on disk;
    // the next writing command (`sync`) renames it to `.bad`.
    assert!(file.exists(), "status must not rename corrupt state file");
    assert!(!Path::new(&gitdir).join("aigit-work.json.bad").exists());

    // Found again, it takes the change's first version for its own (one of
    // its versions may be a helper's), and what came after is taken in.
    lab.set_line(&w, "f.txt", 8, "eight");
    let r = lab.ok(&w, &["sync"]);
    assert_eq!(r["pending"], serde_json::json!([]), "{r}");
    assert!(Path::new(&gitdir).join("aigit-work.json.bad").exists());
    assert_eq!(lab.change(&w), change);
    let now = versions(&lab, &change);
    assert_eq!(now.len(), 3, "{now:?}");
    assert!(shows(&lab, &now[2], "three") && shows(&lab, &now[2], "eight"));
}

// 事件的序号交出去之前先落盘：断电不会把交出去的序号收回来再给别的事件。
#[test]
fn event_numbers_are_on_the_disk_before_they_are_handed_out() {
    let lab = Lab::new("events-durable");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    let newest = event_max(&lab);
    // Commands may have handed some out already: start again from none.
    clear_durable(&lab);
    // Asking with `on_disk: true` does not flush and only returns already-durable events (none).
    let on_disk = lab.request(json!({"op": "events", "since": 0, "on_disk": true}));
    assert_eq!(on_disk.json["events"], json!([]), "{}", on_disk.out);
    assert_eq!(on_disk.json["next"], 0, "{}", on_disk.out);
    assert_eq!(durable(&lab), 0);
    // Asking without `on_disk` flushes all events to disk before replying.
    let r = lab.request(json!({"op": "events", "since": 0}));
    assert_eq!(r.json["next"], newest, "{}", r.out);
    assert_eq!(durable(&lab), newest);
}

// 中心丢了这个目录最近记的一版，之后帮手在中心还有的那一版上又发了一版：作者 sync 时把帮手改的
// 接进文件，自己的也留着，不拿自己的文件盖掉帮手的。
#[test]
fn a_helpers_version_on_what_the_center_kept_is_taken_in() {
    let lab = Lab::new("lost-then-helper");
    let (w, change, had) = two_versions(&lab);
    delete_versions(&lab, Some(&had[1]), None);
    let v1 = &had[0];
    let repo = lab.repo();
    let base = lab.git(&repo, &["rev-parse", &format!("{v1}^")]);
    let text = lab.git(&repo, &["show", &format!("{v1}:f.txt")]);
    let mut lines: Vec<&str> = text.lines().collect();
    lines[4] = "helper";
    let content = lines.join("\n") + "\n";
    let helper = helper_version(&lab, &change, v1, &base, "f.txt", &content);
    let r = lab.request(json!({
        "op": "publish", "change": change, "commit": helper, "expect": {"latest": v1}
    }));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);

    let r = lab.ok(&w, &["sync"]);
    assert_eq!(r["pending"], json!([]), "{r}");
    assert_eq!(lab.line(&w, "f.txt", 5), "helper", "{r}");
    assert_eq!(lab.line(&w, "f.txt", 3), "three");
    let now = versions(&lab, &change);
    let newest = now.last().unwrap();
    assert!(
        shows(&lab, newest, "helper") && shows(&lab, newest, "three"),
        "{now:?}"
    );
}

// 中心丢了最近一版，文件也没再改：publish 照样把现在的文件补记上，不因为“和上次记的一样”就不记。
#[test]
fn a_lost_version_is_recorded_again_with_nothing_changed() {
    let lab = Lab::new("lost-version-same");
    let (w, change, had) = two_versions(&lab);
    delete_versions(&lab, Some(&had[1]), None);
    let status = lab.quiet(&w, &["status", "--no-plugins"]);
    assert_eq!(status["record"]["state"], "unknown", "{status}");
    assert_eq!(status["record"]["reason"], "version_missing", "{status}");
    let r = lab.ok(&w, &["publish"]);
    let now = versions(&lab, &change);
    assert_eq!(now.len(), 2, "{now:?} {r}");
    assert!(shows(&lab, &now[1], "three"));
}

// 排队号交出去之前先落盘：断电不会把交出去的号收回来，再给别的请求。原位换版本、
// 已经排着时返回原来的号，也一样等落盘；水位和事件的是同一个（`events_durable`）。
#[test]
fn queue_numbers_are_on_the_disk_before_they_are_handed_out() {
    let lab = Lab::new("queue-durable");
    // The newest event about entry `id`, as the database has it.
    let said = |lab: &Lab, id: i64| -> i64 { event_seq_for_entry(lab, id) };
    // With a pre-land check, the first enqueue stays queued so we can test both
    // initial durability, in-place replacement durability, and revert durability.
    lab.hook("cat > /dev/null; exit 0");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let r = lab.quiet(&w, &["land", "--no-wait"]);
    let first = r["entry"]["entry"].as_i64().unwrap();
    assert!(durable(&lab) >= said(&lab, first), "{r}");
    // Another version put in its place: the same number, the newer version.
    lab.set_line(&w, "f.txt", 2, "three");
    let r = lab.quiet(&w, &["land", "--no-wait"]);
    assert_eq!(r["entry"]["entry"], first, "{r}");
    assert!(durable(&lab) >= said(&lab, first), "{r}");
    lab.quiet(&lab.repo(), &["queue", "run"]);
    // Also check immediate-landing durability (without hooks) and revert durability.
    std::fs::remove_file(lab.data().join("hooks").join("pre-land")).unwrap();
    let landing = lab.main();
    let r = lab.request(json!({"op": "enqueue", "revert": landing}));
    let second = r.json["entry"].as_i64().unwrap();
    assert!(second > first, "{}", r.out);
    assert!(durable(&lab) >= said(&lab, second), "{}", r.out);
}

// 第二版 publish 与写入事件的 verdict 返回前，新事件序号必须已经落盘（events_durable >= MAX(seq)）。
#[test]
fn verdict_and_second_publish_are_durable_before_returning() {
    let lab = Lab::new("verdict-pub2-durable");
    let max_event = |lab: &Lab| -> i64 { event_max(lab) };

    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "v1");
    lab.quiet(&w, &["publish"]);
    assert_eq!(durable(&lab), max_event(&lab), "after 1st publish");

    // Second publish: opened_seq is from v1, yet v2's `version` event must still be durable.
    lab.set_line(&w, "f.txt", 2, "v2");
    lab.quiet(&w, &["publish"]);
    assert_eq!(
        durable(&lab),
        max_event(&lab),
        "2nd publish must flush its new version event before returning"
    );

    // Enqueue under a required check, then submit `verdict` (`pending` -> `waiting` event,
    // and `fail` -> `rejected` event): both must flush before `verdict` returns.
    lab.git(&lab.repo(), &["config", "--add", "aigit.preLand", "gate"]);
    let change = lab.change(&w);
    let vers = versions(&lab, &change);
    let enq = lab.request(json!({"op": "enqueue", "change": change, "version": vers[1]}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    let cand = enq.json["candidate"].as_str().unwrap().to_string();

    let v_wait = lab.request(json!({
        "op": "verdict",
        "by": "gate",
        "commit": cand,
        "decision": "pending",
        "message": "still running",
    }));
    assert_eq!(v_wait.code, 0, "{}", v_wait.out);
    assert_eq!(
        durable(&lab),
        max_event(&lab),
        "verdict producing waiting event must flush before returning"
    );

    let v_fail = lab.request(json!({
        "op": "verdict",
        "by": "gate",
        "commit": cand,
        "decision": "fail",
        "message": "broken",
    }));
    assert_eq!(v_fail.code, 0, "{}", v_fail.out);
    assert_eq!(
        durable(&lab),
        max_event(&lab),
        "verdict producing rejected event must flush before returning"
    );
}
