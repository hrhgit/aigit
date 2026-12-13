//! Two writers share a file. Two queue processes see the same work, and a
//! third, idle checkout must advance even when one of the writers cannot.
use crate::common::{LINES, Lab, ReleaseGate, WAIT_LIMIT};
use crate::{NR, assert_trunk_and_main_branch_level, head, staged};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

/// Both `land` processes have published on the same base before either may
/// enqueue. The winner is deliberately unspecified.
fn submit(lab: &Lab, writers: [&Path; 2]) -> [Value; 2] {
    let gates = ["land-a", "land-b"].map(|name| lab.root.join(name));
    std::thread::scope(|scope| {
        let jobs = [0, 1].map(|i| {
            let gate = &gates[i];
            fs::create_dir(gate).unwrap();
            scope.spawn(move || {
                let pause = format!("report={}", gate.display());
                lab.run_timeout(
                    writers[i],
                    &["land", "--no-wait"],
                    &[NR, ("AIGIT_TEST_PAUSE", &pause)],
                    None,
                    WAIT_LIMIT,
                )
            })
        });
        let release = gates.each_ref().map(|g| ReleaseGate(g));
        lab.wait_until("both land commands published before enqueue", || {
            gates.iter().all(|g| g.join("reached").exists())
                || jobs.iter().any(|job| job.is_finished())
        });
        assert!(gates.iter().all(|g| g.join("reached").exists()));
        drop(release);
        jobs.map(|job| {
            let r = job.join().unwrap();
            assert_eq!(r.code, 0, "{} {}", r.out, r.err);
            assert!(r.json["entry"]["entry"].is_i64(), "{}", r.out);
            r.json["entry"].clone()
        })
    })
}

/// The first runner has read its tickets. A second runner from C must be
/// able to finish while the first is still alive, without a third sweep.
fn run_queues(lab: &Lab, c: &Path) {
    let gate = lab.root.join("queue");
    fs::create_dir(&gate).unwrap();
    let pause = format!("spread_before_open={}", gate.display());
    std::thread::scope(|scope| {
        let run = |dir: &Path, env: &[(&str, &str)]| {
            let r = lab.run_timeout(dir, &["queue", "run"], env, None, WAIT_LIMIT);
            assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        };
        let first = scope.spawn(move || run(&lab.repo(), &[NR, ("AIGIT_TEST_PAUSE", &pause)]));
        let release = ReleaseGate(&gate);
        lab.wait_until("first runner sampled tickets", || {
            gate.join("reached").exists() || first.is_finished()
        });
        assert!(gate.join("reached").exists());
        run(c, &[NR]);
        assert!(
            !first.is_finished(),
            "first runner did not overlap the second"
        );
        assert_eq!(head(lab, c), lab.main());
        drop(release);
        first.join().unwrap();
    });
}

fn assert_clean_checkout(lab: &Lab, dir: &Path, main: &str, expected: &str) {
    assert_eq!(head(lab, dir), main, "{}", dir.display());
    assert_eq!(lab.read(dir, "f.txt"), expected, "{}", dir.display());
    assert_eq!(lab.status(dir), "", "{}", dir.display());
    lab.assert_followed(dir, main);
}

fn race(name: &str, same_line: bool) {
    let lab = Lab::new(name);
    let initial = lab.main();
    let (a, b, c) = (lab.connect("a"), lab.connect("b"), lab.connect("c"));
    let writers = [a.as_path(), b.as_path()];
    lab.set_line(&a, "f.txt", 2, "from-a");
    lab.set_line(&b, "f.txt", if same_line { 2 } else { 9 }, "from-b");
    let originals = writers.map(|dir| lab.read(dir, "f.txt"));
    let submitted = submit(&lab, writers);
    assert_ne!(submitted[0]["entry"], submitted[1]["entry"]);
    run_queues(&lab, &c);

    let main = lab.main();
    let entries = lab.entries();
    assert_eq!(entries.len(), 2, "{entries:?}");
    let outcomes = submitted.each_ref().map(|request| {
        entries
            .iter()
            .find(|e| {
                e["entry"] == request["entry"]
                    && e["change"] == request["change"]
                    && e["version"] == request["version"]
            })
            .unwrap_or_else(|| panic!("missing {request} in {entries:?}"))
    });
    let expected = if same_line {
        let winner = outcomes
            .iter()
            .position(|e| e["state"] == "landed")
            .unwrap();
        let loser = 1 - winner;
        let rejected = outcomes[loser];
        assert_eq!(rejected["state"], "rejected", "{entries:?}");
        assert_eq!(rejected["reason"], "conflict", "{rejected}");
        assert_eq!(rejected["detail"]["paths"], json!(["f.txt"]));
        assert_eq!(lab.read(writers[loser], "f.txt"), originals[loser]);
        assert_eq!(head(&lab, writers[loser]), initial);
        assert_eq!(staged(&lab, writers[loser], "f.txt"), LINES.trim_end());
        assert_eq!(lab.status(writers[loser]), " M f.txt");
        assert_eq!(
            lab.follow_reason(writers[loser], &main).as_deref(),
            Some("blocked")
        );
        assert_clean_checkout(&lab, writers[winner], &main, &originals[winner]);
        originals[winner].clone()
    } else {
        assert!(
            outcomes.iter().all(|e| e["state"] == "landed"),
            "{entries:?}"
        );
        let merged = originals[0].replace("9\n", "from-b\n");
        for dir in writers {
            assert_clean_checkout(&lab, dir, &main, &merged);
        }
        merged
    };
    let landed = if same_line { 1 } else { 2 };
    assert_eq!(lab.commits_on_main(), 1 + landed);
    assert_eq!(lab.count("landed", None), landed);
    assert_trunk_and_main_branch_level(&lab, &main);
    assert_eq!(lab.on_main("f.txt"), expected.trim_end());
    assert_clean_checkout(&lab, &c, &main, &expected);
}

#[test]
fn disjoint_lines_land_once_each_and_all_three_checkouts_converge() {
    race("parallel-disjoint", false);
}

#[test]
fn same_line_keeps_the_rejected_edit_and_idle_checkout_follows_the_winner() {
    race("parallel-overlap", true);
}
