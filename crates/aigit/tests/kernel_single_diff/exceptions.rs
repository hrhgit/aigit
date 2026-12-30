//! Each exception has its own paired assertion. The regular generator keeps
//! comparing complete replies, all events and all legacy change fields.
use super::*;

fn landing(c: &Center, parent: &str, version: usize, extra: &str) -> String {
    let msg = format!(
        "external\n\nAigit-Change: {CHANGE}\nAigit-Version: {}\n{extra}",
        c.versions[version]
    );
    c.raw_commit(parent, &msg)
}

fn pair() -> Option<[Center; 2]> {
    Some([
        Center::new(baseline()?),
        Center::new(aigit_test_kit::cargo_bin!("aigit").into()),
    ])
}

#[test]
fn late_version_promotion_and_hidden_pending_landing() {
    let Some([old, new]) = pair() else { return };
    let mut before = Vec::new();
    for c in [&old, &new] {
        assert_eq!(
            c.request(json!({"op":"publish", "change":CHANGE,"commit":c.versions[0]}))[0],
            0
        );
        let l = landing(c, &c.base, 1, "");
        c.git(&["update-ref", MAIN, &l]);
        let shown = c.observed();
        assert_eq!(shown[1][1]["changes"][0]["landings"], json!([]));
        let revert = c.request(json!({"op":"enqueue","revert":l}));
        assert_eq!(revert[1]["error"], "not_found");
        before.push(c.canonical(json!([shown, revert])));
    }
    assert_eq!(before[0], before[1]);
    // LateVersionPromotion: the landing arrived before its version. Only the new
    // reader can now report it and issue the missed landed event.
    for (c, promoted) in [(&old, false), (&new, true)] {
        let l = c.git(&["rev-parse", MAIN]);
        let r = c.request(json!({"op":"publish","change":CHANGE,"commit":c.versions[1]}));
        assert_eq!(r[0], 0);
        let [events, changes] = c.observed();
        let item = &changes[1]["changes"][0];
        assert_eq!(item["latest_landed"], promoted);
        assert_eq!(item["landing_count"], i64::from(promoted));
        let es: Vec<_> = events[1]["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "landed")
            .collect();
        assert_eq!(es.len(), usize::from(promoted));
        if promoted {
            assert_eq!(es[0]["data"]["main"], l);
            assert_eq!(item["landings"][0]["main_commit"], l);
        }
    }
}

#[test]
fn reachable_rollback_retracts_pending_landing_with_identical_tree() {
    let Some([old, new]) = pair() else { return };
    // ReachableRollback: a same-tree landing still needs a revert trailer so
    // publishing its version later cannot resurrect content already taken back.
    for (c, expected) in [(&old, "noop"), (&new, "landed")] {
        let l = landing(c, &c.base, 0, "");
        c.git(&["update-ref", MAIN, &l]);
        let r = c.request(json!({"op":"enqueue", "to":c.base,"expect":{"main":l}}));
        assert_eq!(r[0], 0);
        assert_eq!(r[1]["state"], expected);
        if expected == "landed" {
            let msg = c.git(&["log", "-1", "--format=%B", MAIN]);
            assert!(msg.lines().any(|line| line == format!("Aigit-Revert: {l}")));
        }
    }
}

#[test]
fn mixed_trailers_count_as_an_external_commit() {
    let Some([old, new]) = pair() else { return };
    // MixedTrailers: accepting both an empty revert and a landing would give a
    // single commit incompatible meanings. The new reader counts it as ordinary.
    for (c, expected) in [(&old, 0), (&new, 1)] {
        assert_eq!(
            c.request(json!({"op":"publish","change":CHANGE,"commit":c.versions[0]}))[0],
            0
        );
        let l = landing(c, &c.base, 0, "Aigit-Revert: ");
        c.git(&["update-ref", MAIN, &l]);
        let [events, changes] = c.observed();
        let es = events[1]["events"].as_array().unwrap();
        assert_eq!(es.last().unwrap()["data"]["external"], expected);
        assert_eq!(changes[1]["changes"][0]["landing_count"], 1 - expected);
    }
}

#[test]
fn orphan_rejection_reads_one_commit_at_any_indexed_depth_without_git_library() {
    for depth in [100, 2048] {
        let c = Center::new(aigit_test_kit::cargo_bin!("aigit").into());
        let mut input = String::new();
        for i in 0..depth {
            input.push_str(&format!(
                "commit refs/heads/deep\ncommitter t <t@t> {} +0000\ndata 2\nx\n",
                1700000001 + i
            ));
            if i == 0 {
                input.push_str(&format!("from {}\n", c.base));
            }
        }
        use std::{io::Write, process::Stdio};
        let mut child = c
            .lab
            .command("git", &c.lab.repo())
            .args(["fast-import", "--quiet"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
        c.git(&["update-ref", MAIN, "refs/heads/deep"]);
        assert_eq!(c.request(json!({"op":"main"}))[0], 0);
        let tree = c.git(&["rev-parse", "HEAD^{tree}"]);
        let orphan = c.git(&["commit-tree", &tree, "-m", "orphan"]);
        let trace = c.lab.root.join("orphan.trace");
        let run = c.lab.run(
            &c.lab.repo(),
            &["request"],
            &[
                ("AIGIT_NO_LIB", "1"),
                ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
            ],
            Some(&json!({"protocol":2,"op":"advance","commit":orphan,"shared":true}).to_string()),
        );
        assert_eq!(run.json["error"], "not_fast_forward");
        let text = std::fs::read_to_string(trace).unwrap();
        let mut steps = 0;
        for line in text.lines() {
            let e: Value = serde_json::from_str(line).unwrap();
            if e["event"] != "start" {
                continue;
            }
            let args = e["argv"].as_array().unwrap();
            for a in args {
                assert!(
                    !matches!(a.as_str(), Some("merge-base" | "rev-list")),
                    "{args:?}"
                );
                if a == "log" {
                    assert!(
                        args.contains(&json!("-1")) && args.contains(&json!(orphan)),
                        "{args:?}"
                    );
                    steps += 1;
                }
            }
        }
        assert_eq!(steps, 1, "depth={depth}");
    }
}

#[test]
fn rewrite_restoring_or_replacing_a_commit_preserves_the_final_legacy_view() {
    let Some([old, new]) = pair() else { return };
    let mut expected = Vec::new();
    for c in [&old, &new] {
        assert_eq!(
            c.request(json!({"op":"publish","change":CHANGE,"commit":c.versions[0]}))[0],
            0
        );
        let a = landing(c, &c.base, 0, "");
        let b = c.raw_commit(
            &c.base,
            &format!(
                "replacement\n\nAigit-Change: {CHANGE}\nAigit-Version: {}",
                c.versions[0]
            ),
        );
        for tip in [&a, &c.base, &a, &b] {
            c.git(&["update-ref", MAIN, tip]);
            assert_eq!(c.request(json!({"op":"main"}))[0], 0);
        }
        let [events, changes] = c.observed();
        let view = &changes[1]["changes"][0];
        assert_eq!(view["landing_count"], 1);
        assert_eq!(view["landings"][0]["main_commit"], b);
        expected.push(c.canonical(view.clone()));
        if c.bin == new.bin {
            let mut transitions = Vec::new();
            for e in events[1]["events"].as_array().unwrap() {
                match e["kind"].as_str() {
                    Some("landed") => transitions.push((true, e["data"]["main"].clone())),
                    Some("reverted") => transitions.push((false, e["data"]["landing"].clone())),
                    _ => {}
                }
            }
            assert_eq!(
                transitions
                    .iter()
                    .filter(|(on, id)| *on && *id == a)
                    .count(),
                2
            );
            assert_eq!(
                transitions
                    .iter()
                    .filter(|(on, id)| !on && *id == a)
                    .count(),
                2
            );
            assert_eq!(
                transitions
                    .iter()
                    .filter(|(on, id)| *on && *id == b)
                    .count(),
                1
            );
            assert_eq!(transitions.len(), 5);
        }
    }
    assert_eq!(expected[0], expected[1]);
}

#[test]
fn advance_reads_one_range_for_admission_and_reconcile() {
    for shared in [false, true] {
        let c = Center::new(aigit_test_kit::cargo_bin!("aigit").into());
        let middle = c.raw_commit(&c.base, "middle");
        let tip = c.raw_commit(&middle, "tip");
        let range = format!("{}..{tip}", c.base);
        let trace = c.lab.root.join("range.trace");
        let r = c.lab.run(
            &c.lab.repo(),
            &["request"],
            &[
                ("AIGIT_NO_LIB", "1"),
                ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
            ],
            Some(&json!({"op":"advance","protocol":2,"commit":tip,"shared":shared}).to_string()),
        );
        assert_eq!(r.json["advanced"], true, "{}", r.out);
        let walks: Vec<Value> = std::fs::read_to_string(trace)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let ev: Value = serde_json::from_str(line).unwrap();
                if ev["event"] != "start" {
                    return None;
                }
                let args = ev["argv"].as_array().unwrap();
                args.iter().any(|a| *a == range).then(|| ev["argv"].clone())
            })
            .collect();
        assert_eq!(walks.len(), 1, "shared={shared}: {walks:?}");
    }
}

#[test]
fn shared_verification_releases_queue_lock_and_rechecks_both_tips() {
    use aigit_core::platform::{lock_at, try_take};
    use std::{
        fs,
        io::Write,
        process::Stdio,
        time::{Duration, Instant},
    };
    let c = Center::new(aigit_test_kit::cargo_bin!("aigit").into());
    let to = c.raw_commit(&c.base, "the verified tip");
    let other = c.raw_commit(&c.base, "concurrent move");
    let dir = c.lab.root.join("pause-verify");
    fs::create_dir(&dir).unwrap();
    let mut child = c
        .lab
        .command(c.bin.to_str().unwrap(), &c.lab.repo())
        .arg("request")
        .env(
            "AIGIT_TEST_PAUSE",
            format!("advance_verified={}", dir.display()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let req = json!({"protocol":2,"op":"advance","commit":to,"shared":true});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(req.to_string().as_bytes())
        .unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !dir.join("reached").exists() {
        assert!(Instant::now() < until, "verification did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
    {
        let lock = lock_at(&c.lab.data().join("queue.lock")).unwrap();
        assert!(try_take(&lock).unwrap());
        c.git(&["update-ref", MAIN, &other, &c.base]);
    }
    fs::write(dir.join("go"), "").unwrap();
    let out = child.wait_with_output().unwrap();
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["error"], "not_fast_forward");
    assert_eq!(c.git(&["rev-parse", MAIN]), other);
}
