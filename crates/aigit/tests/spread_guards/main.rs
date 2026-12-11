//! Guards keeping main from being spread into busy, edited, conflicting, or
//! blocked work directories (docs/core/workdir.md;
//! docs/core/acceptance/README.md #54, #55, #57, #82).
#[path = "../common/mod.rs"]
mod common;
mod ignored_and_races;

use common::{Lab, landed, strings};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

pub(crate) fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

pub(crate) fn land(lab: &Lab, dir: &Path) {
    assert!(landed(&lab.ok(dir, &["land"])));
    lab.settle();
}

fn versions(lab: &Lab, dir: &Path) -> Value {
    lab.quiet(dir, &["status"])["status"]["versions"].clone()
}

pub(crate) fn brought(run: &Value) -> Vec<String> {
    let name = |dir: String| dir.rsplit(['/', '\\']).next().unwrap_or("").to_string();
    strings(&run["brought"]).into_iter().map(name).collect()
}

// 54. 主干改到的文件里，有这个目录自己也改了的（哪怕改的是另一处、sync 能合上）：
//     整个目录不动，别的文件也不更新。留给它自己 sync。
#[test]
fn a_file_changed_here_too_keeps_the_whole_directory_back() {
    let lab = Lab::new("s-own");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.set_line(&w2, "f.txt", 9, "nine here");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.write(&w1, "new.txt", "new\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start);
    assert_eq!(lab.line(&w2, "f.txt", 2), "2");
    assert!(!w2.join("new.txt").exists(), "all of main or none of it");
    assert_eq!(lab.status(&w2), " M f.txt");
    let st = lab.ok(&w2, &["status"]);
    assert_eq!(st["behind"], true, "{st}");
    assert_eq!(st["caught_up_from"], Value::Null, "{st}");

    let r = lab.ok(&w2, &["sync"]);
    assert_eq!(r["merged"], true, "{r}");
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.line(&w2, "f.txt", 9), "nine here");
    assert_eq!(lab.read(&w2, "new.txt"), "new\n");
}

// 54. 主干删掉了这个目录改过的文件：合不到一起，不动。
#[test]
fn what_conflicts_with_main_is_left_to_whoever_works_there() {
    let lab = Lab::new("s-conflict");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    lab.write(&w2, "g.txt", "changed here\n");
    fs::remove_file(w1.join("g.txt")).unwrap();
    lab.write(&w1, "new.txt", "new\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), start);
    assert!(!w2.join("new.txt").exists());
    assert_eq!(lab.read(&w2, "g.txt"), "changed here\n");
    let blocked = lab.run(&w2, &["sync"], &[], None);
    assert_eq!(blocked.code, 1, "{} {}", blocked.out, blocked.err);
    assert_eq!(strings(&blocked.json["pending"]), ["g.txt"]);
}

// 55. 那里正有命令在跑：不持全局锁空等，立刻跳过且不推进 spread_seen；命令放开锁后下一次铺主干即跟上，铺完后不再反复试。
#[test]
fn a_directory_is_not_moved_under_a_command_running_in_it() {
    let lab = Lab::new("s-busy");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("report={}", gate.display());
    std::thread::scope(|s| {
        let looking = s.spawn(|| {
            lab.run(
                &w2,
                &["status"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("the command to be in the directory", || {
            gate.join("reached").exists() || looking.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "pause point report was never reached"
        );
        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let waited = Instant::now();
        let run = lab.ok(&repo, &["queue", "run"]);
        assert_eq!(brought(&run), ["w1"], "{run}");
        assert!(
            waited.elapsed() < Duration::from_secs(2),
            "spread must not hold spread.lock spinning 2s (took {:?})",
            waited.elapsed()
        );
        assert_eq!(head(&lab, &w2), start);
        assert_eq!(lab.line(&w2, "f.txt", 2), "2");
        fs::write(gate.join("go"), "").unwrap();
        let r = looking.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    });
    let again = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(
        brought(&again),
        ["w2"],
        "spread_seen stayed behind after lock skip so next run catches w2 up: {again}"
    );
    let settled = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(
        brought(&settled),
        [""; 0],
        "not tried again once spread_seen caught up"
    );
    let st = lab.ok(&w2, &["status"]);
    assert_eq!(st["behind"], false);
    assert!(
        st["catch_up_error"].is_null(),
        "Busy never writes catch_up_error: {st}"
    );
    lab.set_line(&w1, "f.txt", 3, "three");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.line(&w2, "f.txt", 3), "three");
}

// 55. 正忙的目录跳过后不记 catch_up_error，空闲后下一次主干推进或 sync 即跟上。
#[test]
fn a_busy_directory_skips_immediately_and_catches_up_next_round() {
    let lab = Lab::new("s-busy-skip");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("report={}", gate.display());
    std::thread::scope(|s| {
        let looking = s.spawn(|| {
            lab.run(
                &w2,
                &["status"],
                &[
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                    ("AIGIT_NO_RUNNER", "1"),
                ],
                None,
            )
        });
        lab.wait_until("the command to be in the directory", || {
            gate.join("reached").exists() || looking.is_finished()
        });
        assert!(gate.join("reached").exists());
        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let started = Instant::now();
        let run = lab.ok(&repo, &["queue", "run"]);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(brought(&run), ["w1"], "{run}");
        assert_eq!(head(&lab, &w2), start);
        fs::write(gate.join("go"), "").unwrap();
        assert_eq!(looking.join().unwrap().code, 0);
    });
    assert!(lab.ok(&w2, &["status"])["catch_up_error"].is_null());
    lab.ok(&w2, &["sync"]);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
}

// 55. git 的操作做到一半（没做完的 merge），或者冲突标记还没解：不动。做完之后，主干下次再动时跟上。
#[test]
fn a_directory_half_way_through_something_is_left_alone() {
    let lab = Lab::new("s-midway");
    let (w1, w2, w3) = (lab.connect("w1"), lab.connect("w2"), lab.connect("w3"));
    lab.write(&w2, "side.txt", "side\n");
    lab.git(&w2, &["add", "-A"]);
    lab.git(&w2, &["commit", "-q", "-m", "side"]);
    lab.git(&w2, &["branch", "side"]);
    lab.git(&w2, &["reset", "-q", "--hard", "HEAD~1"]);
    lab.git(&w2, &["merge", "-q", "--no-commit", "--no-ff", "side"]);
    lab.set_line(&w3, "f.txt", 5, "five here");
    lab.set_line(&w1, "f.txt", 5, "five landed");
    land(&lab, &w1);
    assert_eq!(strings(&lab.ok(&w3, &["merge"])["unresolved"]), ["f.txt"]);
    let (at2, at3) = (head(&lab, &w2), head(&lab, &w3));

    lab.write(&w1, "new.txt", "new\n");
    land(&lab, &w1);
    for (w, at) in [(&w2, &at2), (&w3, &at3)] {
        assert_eq!(&head(&lab, w), at);
        assert!(!w.join("new.txt").exists());
    }
    assert!(lab.read(&w3, "f.txt").contains("<<<<<<<"));

    lab.git(&w2, &["merge", "--abort"]);
    lab.set_line(&w3, "f.txt", 5, "five settled");
    lab.ok(&w3, &["sync"]);
    lab.write(&w1, "more.txt", "more\n");
    land(&lab, &w1);
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.read(&w2, "more.txt"), "more\n");
    assert_eq!(lab.read(&w3, "more.txt"), "more\n");
    assert_eq!(lab.line(&w3, "f.txt", 5), "five settled");
}

// 55. 这个目录自己的落地请求还在队列里等：不动它，等落地的那条命令（或者下一条）自己并。
#[test]
fn a_directory_whose_landing_is_waiting_is_left_alone() {
    let lab = Lab::new("s-queued");
    let hold = lab.root.join("hold-w2");
    lab.hook(&format!(
        "cat > /dev/null\nif [ -f '{}' ]; then echo '{{\"decision\":\"pending\",\"note\":\"waiting\"}}'; exit 0; fi\nexit 0",
        hold.display()
    ));
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.quiet(&w1, &["land", "--no-wait"]);
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("spread={}", gate.display());
    let based = std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("the runner to come to the directories", || {
            gate.join("reached").exists() || running.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "pause point spread was never reached"
        );
        // Keep w2's landing genuinely waiting in the queue after spread so the
        // runner's post-unlock queue recheck leaves w2 waiting instead of landing it.
        fs::write(&hold, "").unwrap();
        lab.write(&w2, "mine.txt", "mine\n");
        let queued = lab.quiet(&w2, &["land", "--no-wait"]);
        let change = queued["entry"]["change"].as_str().unwrap().to_string();
        let entry_id = queued["entry"]["entry"].as_i64().unwrap();
        let based = (head(&lab, &w2), versions(&lab, &w2), change, entry_id);
        lab.write(&repo, "outside.txt", "by hand\n");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "by hand"]);
        lab.quiet(&repo, &["status"]);
        assert_eq!(lab.main(), lab.branch_main());
        assert_ne!(lab.main(), based.0);
        let _ = fs::remove_file(gate.join("reached"));
        fs::write(gate.join("go"), "").unwrap();
        // Main moved while Round 1 paused at `spread`, so `run_queue` loops for
        // a second `spread` round; let that round pass the pause point too.
        lab.wait_until("second spread round or completion", || {
            gate.join("reached").exists() || running.is_finished()
        });
        if gate.join("reached").exists() {
            let _ = fs::remove_file(gate.join("reached"));
            fs::write(gate.join("go"), "").unwrap();
        }
        let r = running.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert_eq!(brought(&r.json), ["w1"], "{}", r.out);
        based
    });
    let (at, recorded, change, entry_id) = based;
    assert_eq!(head(&lab, &w2), at, "left alone while its landing waits");
    assert!(!w2.join("outside.txt").exists());
    assert_eq!(versions(&lab, &w2), recorded);
    fs::remove_file(&hold).unwrap();
    lab.quiet(&repo, &["queue", "retry", &entry_id.to_string()]);
    let run = lab.ok(&repo, &["queue", "run"]);
    assert_eq!(brought(&run), ["w1", "w2"], "{run}");
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.read(&w2, "outside.txt"), "by hand\n");
    let shown = lab.ok(&repo, &["show", &change]);
    assert_eq!(shown["versions"], recorded, "nothing was recorded for it");
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
}

// 55. 等落地的那条命令刚被告知落地了、还没接着往下做：这个目录算有命令在用，不动它，由那条命令自己并。
#[test]
fn a_directory_whose_command_waits_for_its_landing_is_left_to_it() {
    let lab = Lab::new("s-waiting");
    lab.hook("cat > /dev/null; exit 0");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let gate = lab.root.join("gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("work_landed={}", gate.display());
    lab.write(&w2, "mine.txt", "mine\n");
    std::thread::scope(|s| {
        let landing = s.spawn(|| {
            let envs = [
                ("AIGIT_TEST_PAUSE", pause.as_str()),
                ("AIGIT_NO_RUNNER", "1"),
            ];
            lab.run(&w2, &["land"], &envs, None)
        });
        lab.wait_until("its request to be in the queue", || {
            !lab.quiet(&repo, &["queue", "ls", "--all"])["entries"]
                .as_array()
                .is_none_or(Vec::is_empty)
                || landing.is_finished()
        });
        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let run = lab.ok(&repo, &["queue", "run"]);
        assert_eq!(run["processed"], 2, "{run}");
        assert_eq!(brought(&run), ["w1"], "{run}");
        lab.wait_until("w2 land to reach work_landed pause", || {
            gate.join("reached").exists() || landing.is_finished()
        });
        assert!(gate.join("reached").exists(), "it was told, and waits");
        assert_eq!(head(&lab, &w2), start);
        assert_eq!(lab.line(&w2, "f.txt", 2), "2");
        fs::write(gate.join("go"), "").unwrap();
        let r = landing.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert_eq!(r.json["work"]["merged"], true, "{}", r.out);
        assert_eq!(r.json["work"]["caught_up_from"], Value::Null, "{}", r.out);
        assert_eq!(r.json["work"]["closed"], "landed", "{}", r.out);
    });
    assert_eq!(head(&lab, &w2), lab.main());
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(lab.status(&w2), "");
}
