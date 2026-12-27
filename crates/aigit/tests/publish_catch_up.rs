//! `aigit publish --catch-up` peer-only catch-up boundaries, own missed-landing
//! preservation, `aigit.follow=false`, revert + staged-path handling,
//! `aigit.followCommand`, main checkout, queued-entry guard, and git process cost.

use crate::common::{self, Lab, Run, landed, write_exec};
use serde_json::{Value, json};
use std::fs;
use std::fs::OpenOptions;
use std::path::Path;

fn hold(lab: &Lab, dir: &Path, keys: &[&str]) {
    for k in keys {
        lab.quiet(dir, &["hold", k, "--for", "600"]);
    }
}

fn setup_held_peer(
    name: &str,
    keys: &[&str],
    peer_line2: &str,
) -> (Lab, std::path::PathBuf, std::path::PathBuf, String) {
    let lab = Lab::new(name);
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    let start = lab.main();
    hold(&lab, &a, keys);
    lab.set_line(&b, "f.txt", 2, peer_line2);
    land(&lab, &b);
    (lab, a, b, start)
}

fn show_line2(lab: &Lab, dir: &Path, rev: &str, file: &str) -> Option<String> {
    lab.git(dir, &["show", &format!("{rev}:{file}")])
        .lines()
        .nth(1)
        .map(str::to_string)
}

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn publish_with_lock(lab: &Lab, dir: &Path, lock_path: &Path) -> Run {
    let gate = lab.root.join("catch-up-lock-gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("catch_up_before_finalize={}", gate.display());
    std::thread::scope(|s| {
        let running = s.spawn(|| {
            lab.run(
                dir,
                &["publish", "--release-hold", "h1", "--catch-up"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("catch-up paused before finalize", || {
            gate.join("reached").exists() || running.is_finished()
        });
        assert!(gate.join("reached").exists());
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock_path)
            .unwrap();
        if lock_path.file_name().and_then(|n| n.to_str()) != Some("index.lock") {
            lock.lock().unwrap();
        }
        lab.write(dir, "g.txt", "external edit\n");
        fs::write(gate.join("go"), "").unwrap();
        let result = running.join().unwrap();
        drop(lock);
        fs::remove_file(lock_path).unwrap();
        result
    })
}

fn assert_staged_index(lab: &Lab, dir: &Path, f_line2: &str) {
    assert_eq!(show_line2(lab, dir, "", "f.txt").as_deref(), Some(f_line2));
    assert_eq!(lab.git(dir, &["show", ":staged.txt"]), "staged-only");
    assert_eq!(
        lab.git(dir, &["diff", "--cached", "--name-only"]),
        "staged.txt"
    );
}

fn assert_report_flags(
    report: &Value,
    base: &str,
    behind: bool,
    merging: Option<&str>,
    unfinished: bool,
    ctx: &str,
) {
    assert_eq!(
        (
            report["base"].as_str(),
            report["behind"].as_bool(),
            report["merging"].as_str(),
            report["unfinished_write"].as_bool(),
            report["catch_up_error"].is_null(),
        ),
        (Some(base), Some(behind), merging, Some(unfinished), true),
        "{ctx}: {report}"
    );
}

#[test]
fn catch_up_lock_busy_reports_behind_and_recovers_without_losing_edits() {
    // Transient locks after file write defer catch-up without dropping the
    // completed publish, journal/merging recovery state, staged entries, or edits.
    for (name, main_checkout, lock_kind, follow_cmd) in [
        ("branch", true, "branch", false),
        ("ref", false, "ref", false),
        ("index", false, "index", false),
        ("follow-cmd-index", false, "index", true),
    ] {
        let lab = Lab::new(&format!("pcu-lock-{name}"));
        let a = if main_checkout {
            lab.repo()
        } else {
            lab.connect("a")
        };
        let peer = lab.connect("peer");
        let m0 = head(&lab, &a);
        hold(&lab, &a, &["h1"]);
        if follow_cmd {
            install_follow_cmd(&lab, &a, "ok");
        }
        lab.write(&a, "local.txt", "local-v1\n");
        lab.write(&a, "staged.txt", "staged-only\n");
        lab.git(&a, &["add", "staged.txt"]);
        lab.set_line(&peer, "f.txt", 2, "peer-m1");
        land(&lab, &peer);
        let m1 = lab.main();
        let gitdir = Path::new(&lab.git(&a, &["rev-parse", "--absolute-git-dir"])).to_path_buf();
        let lock_path = match lock_kind {
            "branch" => lab.data().join("branch.lock"),
            "ref" => {
                let branch = lab.git(&a, &["symbolic-ref", "HEAD"]);
                lab.repo().join(".git").join(format!("{branch}.lock"))
            }
            "index" => gitdir.join("index.lock"),
            _ => unreachable!(),
        };

        let run = publish_with_lock(&lab, &a, &lock_path);
        assert_eq!(run.code, 0, "{name}: {} {}", run.out, run.err);
        let v1 = run.json["published"].as_str().expect("publish preserved");
        assert_eq!(
            lab.git(&a, &["show", &format!("{v1}:local.txt")]),
            "local-v1"
        );
        assert_eq!(show_line2(&lab, &a, v1, "f.txt").as_deref(), Some("2"));
        assert_eq!(run.json["main"], m1, "{name}: {}", run.out);
        assert_report_flags(&run.json, &m0, true, Some(&m1), !follow_cmd, name);
        assert_eq!(gitdir.join("aigit-apply.json").exists(), !follow_cmd);
        if !follow_cmd {
            assert_eq!(
                run.json["unfinished_write_detail"]["verdict"],
                "not_started"
            );
        }
        assert_eq!(head(&lab, &a), m0);
        assert_staged_index(&lab, &a, "2");
        assert_eq!(
            (lab.line(&a, "f.txt", 2), lab.read(&a, "g.txt")),
            ("peer-m1".into(), "external edit\n".into())
        );

        let st = lab.quiet(&a, &["status", "--no-plugins"]);
        assert_report_flags(&st, &m0, true, Some(&m1), !follow_cmd, name);
        assert_eq!(gitdir.join("aigit-apply.json").exists(), !follow_cmd);
        if !main_checkout {
            let dirs = lab.quiet(&lab.repo(), &["dirs", "--status"]);
            let canonical = a.canonicalize().unwrap();
            let row = dirs["dirs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| {
                    d["dir"]
                        .as_str()
                        .and_then(|path| Path::new(path).canonicalize().ok())
                        .is_some_and(|path| path == canonical)
                })
                .unwrap();
            assert_eq!(row["base"], m0, "{name}: {row}");
        }

        let recovered = lab.quiet(&a, &["publish", "--catch-up"]);
        assert_eq!(head(&lab, &a), m1, "{name}: {recovered}");
        if main_checkout {
            assert_eq!(lab.branch_main(), m1);
        }
        assert_report_flags(&recovered, &m1, false, None, false, name);
        let v2 = recovered["published"]
            .as_str()
            .expect("external edit published");
        assert_eq!(
            lab.git(&a, &["show", &format!("{v2}:g.txt")]),
            "external edit"
        );
        assert_staged_index(&lab, &a, "peer-m1");
        assert_eq!(
            (
                lab.line(&a, "f.txt", 2),
                lab.read(&a, "g.txt"),
                lab.read(&a, "local.txt")
            ),
            (
                "peer-m1".into(),
                "external edit\n".into(),
                "local-v1\n".into()
            )
        );
        assert!(!gitdir.join("aigit-apply.json").exists());
        if follow_cmd {
            assert_eq!(
                fs::read_to_string(lab.root.join("fake").join("calls"))
                    .unwrap()
                    .lines()
                    .count(),
                1
            );
        }
    }
}

fn land(lab: &Lab, dir: &Path) {
    assert!(landed(&lab.ok(dir, &["land"])));
    lab.settle();
}

fn enqueue_and_run(lab: &Lab, pub_json: &Value) {
    let cid = pub_json["status"]["change"]["id"].as_str().unwrap();
    let ver = pub_json["published"].as_str().unwrap();
    let req = lab.request(json!({"op": "enqueue", "change": cid, "version": ver}));
    assert_eq!(req.code, 0, "{}", req.out);
    lab.quiet(&lab.repo(), &["queue", "run"]);
}

fn trace_git_starts(trace_dir: &Path) -> Vec<Vec<String>> {
    let mut starts = Vec::new();
    for entry in fs::read_dir(trace_dir).unwrap() {
        let content = fs::read_to_string(entry.unwrap().path()).unwrap();
        for line in content.lines() {
            if let Ok(ev) = serde_json::from_str::<Value>(line)
                && ev["event"] == "start"
            {
                let argv = ev["argv"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                starts.push(argv);
            }
        }
    }
    starts
}

#[test]
fn peer_catch_up_respects_follow_false_and_preserves_own_missed_landing_semantics() {
    // (a) Peer-only update under `aigit.follow=false`: does NOT follow, still publishes cleanly.
    let lab = Lab::new("pcu-follow-false");
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    let start = lab.main();
    lab.no_follow();
    lab.set_line(&b, "f.txt", 2, "peer");
    land(&lab, &b);
    lab.write(&a, "g.txt", "mine\n");
    let r = lab.quiet(&a, &["publish", "--catch-up"]);
    assert!(r["published"].is_string() && r["behind"] == true, "{r}");
    assert_eq!(head(&lab, &a), start, "{r}");
    assert_eq!(lab.line(&a, "f.txt", 2), "2");

    // (b) Own missed landing under `aigit.follow=false`: preserves existing `blocked` error.
    let lab2 = Lab::new("pcu-own-follow-false");
    let a2 = lab2.connect("a");
    lab2.no_follow();
    lab2.set_line(&a2, "f.txt", 2, "own-L1");
    let p1 = lab2.quiet(&a2, &["publish"]);
    enqueue_and_run(&lab2, &p1);
    let blk = lab2.run(
        &a2,
        &["publish", "--catch-up"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(
        (blk.code, blk.json["error"].as_str()),
        (1, Some("blocked")),
        "{}",
        blk.out
    );

    // (c) Own missed landing with remaining hold: preserves `busy`; last hold follows revert cleanly.
    let lab3 = Lab::new("pcu-own-held");
    let (a3, peer3) = (lab3.connect("a"), lab3.connect("peer"));
    hold(&lab3, &a3, &["h1", "h2"]);
    lab3.set_line(&a3, "f.txt", 2, "own-reverted");
    let p2 = lab3.quiet(&a3, &["publish"]);
    enqueue_and_run(&lab3, &p2);
    let l1 = lab3.main();
    lab3.quiet(&peer3, &["revert", &l1]);
    lab3.settle();
    let r1 = lab3.main();
    let busy = lab3.run(
        &a3,
        &["publish", "--release-hold", "h1", "--catch-up"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(
        (busy.code, busy.json["error"].as_str()),
        (1, Some("busy")),
        "{}",
        busy.out
    );

    lab3.write(&a3, "g.txt", "fresh\n");
    let ok = lab3.quiet(&a3, &["publish", "--release-hold", "h2", "--catch-up"]);
    let ver = ok["published"].as_str().expect("fresh g.txt published");
    assert_eq!(head(&lab3, &a3), r1, "{ok}");
    assert_eq!(lab3.line(&a3, "f.txt", 2), "2");
    assert_eq!(lab3.read(&a3, "g.txt"), "fresh\n");
    assert_eq!(show_line2(&lab3, &a3, ver, "f.txt").as_deref(), Some("2"));
}

#[test]
fn last_hold_release_with_revert_and_staged_unique_path() {
    let lab = Lab::new("pcu-revert-staged");
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    let start = lab.main();
    hold(&lab, &a, &["h1", "h2"]);
    lab.write(&a, "staged.txt", "staged-only\n");
    lab.git(&a, &["add", "staged.txt"]);

    // Peer lands f=peer1, reverts it, then lands h=peer2; spread skips held A.
    lab.set_line(&b, "f.txt", 2, "peer1");
    land(&lab, &b);
    let l1 = lab.main();
    lab.quiet(&b, &["revert", &l1]);
    lab.settle();
    lab.write(&b, "h.txt", "peer2\n");
    land(&lab, &b);
    let final_main = lab.main();
    assert_eq!(head(&lab, &a), start);

    let r1 = lab.quiet(&a, &["publish", "--release-hold", "h1", "--catch-up"]);
    assert!(
        head(&lab, &a) == start && r1["published"].is_string(),
        "{r1}"
    );
    assert_eq!(lab.git(&a, &["show", ":staged.txt"]), "staged-only");

    let r2 = lab.quiet(&a, &["publish", "--release-hold", "h2", "--catch-up"]);
    assert_eq!(
        (head(&lab, &a), r2["base"].as_str(), r2["behind"].as_bool()),
        (final_main.clone(), Some(final_main.as_str()), Some(false)),
        "{r2}"
    );
    assert_eq!(lab.line(&a, "f.txt", 2), "2");
    assert_eq!(lab.read(&a, "h.txt"), "peer2\n");
    assert_eq!(lab.read(&a, "staged.txt"), "staged-only\n");
    assert_eq!(lab.git(&a, &["show", ":staged.txt"]), "staged-only");
    assert!(
        lab.status(&a).lines().any(|l| l == "A  staged.txt"),
        "{}",
        lab.status(&a)
    );
}

#[path = "publish_catch_up/command.rs"]
mod command;
use command::install_follow_cmd;

#[test]
fn publish_catch_up_main_checkout_queued_guard_and_path_scope() {
    // (a) Main checkout with two holds: `--release-hold` on last hold brings main checkout up to M1.
    let lab = Lab::new("pcu-main-co");
    let (repo, b) = (lab.repo(), lab.connect("b"));
    let start = lab.main();
    hold(&lab, &repo, &["h1", "h2"]);
    lab.set_line(&b, "f.txt", 2, "peer-main");
    land(&lab, &b);
    let m1 = lab.main();
    assert_eq!(head(&lab, &repo), start);

    let r1 = lab.quiet(&repo, &["publish", "--release-hold", "h1", "--catch-up"]);
    assert_eq!(head(&lab, &repo), start, "{r1}");
    lab.write(&repo, "g.txt", "main-local\n");
    let r2 = lab.quiet(&repo, &["publish", "--release-hold", "h2", "--catch-up"]);
    assert!(
        r2["published"].is_string() && r2["mirror"]["state"] == "level",
        "{r2}"
    );
    assert_eq!(
        (head(&lab, &repo), lab.branch_main()),
        (m1.clone(), m1),
        "{r2}"
    );
    assert_eq!(
        (lab.line(&repo, "f.txt", 2), lab.read(&repo, "g.txt")),
        ("peer-main".into(), "main-local\n".into())
    );

    // (b) Actively queued change (`change_worked_on == true`): defers catch-up and keeps target.
    let (lab2, a2, _b2, s2) = setup_held_peer("pcu-queued-guard", &["h1"], "peer-q");
    lab2.hook("cat >/dev/null\nexit 0");
    lab2.write(&a2, "g.txt", "queued-v1\n");
    let p_q = lab2.quiet(&a2, &["publish"]);
    let req = lab2.request(json!({"op": "enqueue", "change": p_q["status"]["change"]["id"], "version": p_q["published"]}));
    assert_eq!(
        (req.code, req.json["state"].as_str()),
        (0, Some("queued")),
        "{}",
        req.out
    );
    let entry_id = req.json["entry"].as_i64().unwrap();
    let queued_ver = p_q["published"].as_str().unwrap().to_string();
    lab2.write(&a2, "g.txt", "queued-v2\n");
    let r_q = lab2.quiet(&a2, &["publish", "--release-hold", "h1", "--catch-up"]);
    assert!(
        r_q["published"].is_string() && r_q["behind"] == true,
        "{r_q}"
    );
    assert_eq!(head(&lab2, &a2), s2, "{r_q}");
    let entry_after = lab2.entry(entry_id);
    assert_eq!(
        (
            entry_after["state"].as_str(),
            entry_after["version"].as_str()
        ),
        (Some("queued"), Some(queued_ver.as_str())),
        "{entry_after}"
    );

    // (c) `publish --catch-up --path g.txt` must still see unmentioned local edits on f.txt.
    let lab3 = Lab::new("pcu-path-scope");
    let (a3, b3) = (lab3.connect("a"), lab3.connect("b"));
    lab3.write(&a3, "g.txt", "g-init\n");
    lab3.quiet(&a3, &["publish"]);
    let s3 = lab3.main();
    hold(&lab3, &a3, &["h1"]);
    lab3.set_line(&b3, "f.txt", 2, "peer-p");
    land(&lab3, &b3);
    lab3.write(&a3, "g.txt", "g-next\n");
    lab3.set_line(&a3, "f.txt", 8, "unmentioned-local-f");
    let rp = lab3.quiet(
        &a3,
        &[
            "publish",
            "--release-hold",
            "h1",
            "--catch-up",
            "--path",
            "g.txt",
        ],
    );
    assert!(rp["published"].is_string(), "{rp}");
    assert_eq!(head(&lab3, &a3), s3, "{rp}");
    assert_eq!(lab3.line(&a3, "f.txt", 8), "unmentioned-local-f");
    assert_eq!(rp["catch_up_blocked"], json!(["f.txt"]), "{rp}");
}

fn count_add_a(lab: &Lab, dir: &Path, tag: &str, args: &[&str]) -> (common::Run, usize) {
    let tr = lab.root.join(format!("trace-{tag}"));
    fs::create_dir_all(&tr).unwrap();
    let r = lab.run(
        dir,
        args,
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("GIT_TRACE2_EVENT", tr.to_str().unwrap()),
        ],
        None,
    );
    let adds = trace_git_starts(&tr)
        .iter()
        .filter(|argv| argv.iter().any(|x| x == "add") && argv.iter().any(|x| x == "-A"))
        .count();
    (r, adds)
}

fn run_paused_before_catch_up<T>(
    lab: &Lab,
    dir: &Path,
    tag: &str,
    args: &[&str],
    on_pause: impl FnOnce() -> T,
) -> (common::Run, T) {
    let gate = lab.root.join(format!("gate-{tag}"));
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("publish_before_catch_up={}", gate.display());
    std::thread::scope(|s| {
        let h = s.spawn(|| {
            lab.run(
                dir,
                args,
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        let release = common::ReleaseGate(&gate);
        lab.wait_until("paused before catch-up", || {
            gate.join("reached").exists() || h.is_finished()
        });
        assert!(gate.join("reached").exists());
        let extra = on_pause();
        assert!(!h.is_finished(), "publish must remain paused during {tag}");
        drop(release);
        (h.join().unwrap(), extra)
    })
}

#[test]
fn publish_catch_up_rechecks_concurrent_edits_main_snapshot_and_follow_error() {
    // (a) Concurrent local edit on f.txt after publish snapshot: must NOT blindly apply
    // from the earlier snapshot or invoke followCommand over the concurrent edit.
    let (lab, a, _b, start) = setup_held_peer("pcu-concurrent-edit", &["h1"], "peer-f");
    install_follow_cmd(&lab, &a, "ok");
    lab.write(&a, "g.txt", "local-g\n");
    let (run, ()) = run_paused_before_catch_up(
        &lab,
        &a,
        "edit",
        &["publish", "--release-hold", "h1", "--catch-up"],
        || lab.set_line(&a, "f.txt", 2, "concurrent-local-f"),
    );
    assert_eq!(run.code, 0, "{} {}", run.out, run.err);
    let ver = run.json["published"].as_str().expect("local version kept");
    assert_eq!(head(&lab, &a), start, "{}", run.out);
    assert_eq!(lab.line(&a, "f.txt", 2), "concurrent-local-f");
    assert!(!lab.root.join("fake").join("calls").exists());
    assert_eq!(
        run.json["catch_up_blocked"],
        json!(["f.txt"]),
        "{}",
        run.out
    );
    assert_eq!(lab.git(&a, &["show", &format!("{ver}:g.txt")]), "local-g");

    // (b) Concurrent trunk advance M2 during publish: follows only starting main M1.
    let (lab2, a2, b2, _) = setup_held_peer("pcu-concurrent-main", &["h1"], "peer-m1");
    let m1 = lab2.main();
    let (r2, m2) = run_paused_before_catch_up(
        &lab2,
        &a2,
        "main",
        &["publish", "--release-hold", "h1", "--catch-up"],
        || {
            lab2.write(&b2, "h.txt", "peer-m2\n");
            // A still owns its lock. Only wait for B's checkless landing.
            assert!(landed(&lab2.quiet(&b2, &["land", "--no-wait"])));
            lab2.main()
        },
    );
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(head(&lab2, &a2), m1, "{}", r2.out);
    assert!(
        r2.json["base"] == m1 && r2.json["main"] == m2 && r2.json["behind"] == true,
        "{}",
        r2.out
    );
}

#[test]
fn after_publish_failure_never_reports_completed_publish_as_failed() {
    let (lab, a, _b, _) = setup_held_peer("pcu-post-pub-err", &["h1"], "peer-f");
    lab.write(&a, "g.txt", "saved-before-vanish\n");
    let moved = lab.root.join("a-moved-away");
    let (run, ()) = run_paused_before_catch_up(
        &lab,
        &a,
        "vanish",
        &["publish", "--release-hold", "h1", "--catch-up"],
        || fs::rename(&a, &moved).unwrap(),
    );
    assert_eq!(run.code, 0, "{} {}", run.out, run.err);
    let ver = run.json["published"]
        .as_str()
        .expect("published version preserved");
    assert_eq!(
        lab.git(&lab.repo(), &["show", &format!("{ver}:g.txt")]),
        "saved-before-vanish"
    );
    assert!(
        run.json["catch_up_error"]
            .as_str()
            .is_some_and(|s| s.contains("工作目录")),
        "{}",
        run.out
    );
    fs::rename(&moved, &a).unwrap();
    assert!(lab.quiet(&a, &["status", "--no-plugins"])["catch_up_error"].is_string());
}

#[test]
fn normal_path_publish_and_skipped_catch_up_add_zero_git_processes() {
    let lab = Lab::new("pcu-zero-cost");
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    lab.write(&a, "g.txt", "init-g\n");
    lab.quiet(&a, &["publish"]);

    // 1. Normal `publish --path` stays on the zero-add fast path.
    lab.write(&a, "g.txt", "fast-g\n");
    let (r_path, path_adds) = count_add_a(&lab, &a, "path", &["publish", "--path", "g.txt"]);
    assert_eq!(r_path.code, 0, "{} {}", r_path.out, r_path.err);
    assert_eq!(r_path.json["snapshot"], "paths", "{}", r_path.out);
    assert_eq!(path_adds, 0);

    // 2. Behind while held: `publish --catch-up` runs only the single publish `git add -A`.
    lab.quiet(&a, &["hold", "h1", "--for", "600"]);
    lab.set_line(&b, "f.txt", 2, "peer");
    land(&lab, &b);
    let (r_held, held_adds) = count_add_a(&lab, &a, "held", &["publish", "--catch-up"]);
    assert_eq!(r_held.code, 0, "{} {}", r_held.out, r_held.err);
    assert_eq!(held_adds, 1);
}

#[test]
fn peer_catch_up_preserves_local_commit_closes_same_content_and_respects_peer_holds() {
    // (a) Local commit H1 + peer landing M1 -> Aigit-Catch-Up merge, keeps H1 published while C remains held.
    let lab = Lab::new("pcu-commit-and-seen");
    let (a, b, c) = (lab.connect("a"), lab.connect("b"), lab.connect("c"));
    let start = lab.main();
    hold(&lab, &a, &["h1"]);
    hold(&lab, &c, &["hc"]);
    lab.write(&a, "local.txt", "from-commit\n");
    lab.git(&a, &["add", "local.txt"]);
    lab.git(&a, &["commit", "-qm", "keep my commit title"]);
    let h1 = head(&lab, &a);
    lab.set_line(&b, "f.txt", 2, "peer-c");
    land(&lab, &b);
    let m1 = lab.main();
    let pub_a = lab.ok(&a, &["publish", "--release-hold", "h1", "--catch-up"]);
    lab.wait_idle();
    assert!(
        pub_a["published"].is_string() && pub_a["base"] == m1 && pub_a["behind"] == false,
        "{pub_a}"
    );
    assert_eq!(
        (lab.line(&a, "f.txt", 2), lab.read(&a, "local.txt")),
        ("peer-c".into(), "from-commit\n".into())
    );
    assert_eq!(head(&lab, &c), start, "C still holds its own directory");
    lab.quiet(&c, &["hold", "--release", "hc"]);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(head(&lab, &c), m1);
    assert_eq!(lab.line(&c, "f.txt", 2), "peer-c");
    let st_a = lab.quiet(&a, &["status", "--no-plugins"]);
    assert_eq!(
        (
            st_a["unpublished"]["commits"].as_u64(),
            st_a["commits_under_catch_up"]["count"].as_u64(),
            st_a["commits_under_catch_up"]["first"].as_str()
        ),
        (Some(0), Some(1), Some(h1.as_str())),
        "{st_a}"
    );
    assert!(landed(&lab.ok(&a, &["land"])));
    assert_eq!(
        lab.git(&lab.repo(), &["log", "-1", "--format=%s", common::MAIN]),
        "keep my commit title"
    );

    // (b) Same edit as peer converges cleanly and auto-closes change as `empty`.
    lab.settle();
    lab.quiet(&a, &["sync"]);
    lab.quiet(&b, &["sync"]);
    hold(&lab, &a, &["h1"]);
    lab.set_line(&b, "f.txt", 3, "converged");
    land(&lab, &b);
    let m_conv = lab.main();
    lab.set_line(&a, "f.txt", 3, "converged");
    let conv = lab.quiet(&a, &["publish", "--release-hold", "h1", "--catch-up"]);
    assert!(
        conv["base"] == m_conv && conv["behind"] == false && conv["closed"] == "empty",
        "{conv}"
    );
    assert_eq!(lab.ok(&lab.repo(), &["ls"])["changes"], json!([]));
}

#[test]
fn peer_catch_up_blocked_by_ignored_file_preserves_ignored_and_publishes_local() {
    let lab = Lab::new("pcu-ignored-block");
    let repo = lab.repo();
    lab.write(&repo, ".gitignore", "secret.ign\n");
    lab.git(&repo, &["add", ".gitignore"]);
    lab.git(&repo, &["commit", "-qm", "ignore rule"]);
    lab.quiet(&repo, &["status"]);
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    let start = lab.main();
    hold(&lab, &a, &["h1"]);
    lab.write(&a, "secret.ign", "precious-ignored\n");
    lab.write(&a, "g.txt", "local-tracked\n");
    lab.write(&b, "secret.ign", "from-peer\n");
    lab.git(&b, &["add", "-f", "secret.ign"]);
    land(&lab, &b);

    let r = lab.quiet(&a, &["publish", "--release-hold", "h1", "--catch-up"]);
    let ver = r["published"]
        .as_str()
        .expect("publish must not be swallowed");
    assert_eq!(head(&lab, &a), start, "{r}");
    assert!(
        r["behind"] == true
            && r["catch_up_error"]
                .as_str()
                .is_some_and(|s| s.contains("secret.ign")),
        "{r}"
    );
    let st = lab.quiet(&a, &["status", "--no-plugins"]);
    assert!(
        st["catch_up_error"]
            .as_str()
            .is_some_and(|s| s.contains("secret.ign")),
        "{st}"
    );
    assert_eq!(lab.read(&a, "secret.ign"), "precious-ignored\n");
    assert_eq!(
        lab.git(&a, &["show", &format!("{ver}:g.txt")]),
        "local-tracked"
    );
}
