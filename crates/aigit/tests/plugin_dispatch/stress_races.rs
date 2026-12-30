//! High-value concurrency, crash/restart recovery, reinstall stale-batch, and
//! multi-hop nested lock-inheritance scenarios (`docs/plan-local/dispatch.md`).
use super::{barrier_script, has_version, keeper, kept, listed, wait_all_event_locks_free, work};
use crate::common::{Lab, aigit_bin, landed};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

fn cli_val(lab: &Lab, key: &str) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).ok()?;
    db.query_row("SELECT value FROM state WHERE key=?1", [key], |r| r.get(0))
        .ok()
        .filter(|s: &String| !s.is_empty())
}

fn seen_seq(lab: &Lab, name: &str) -> i64 {
    cli_val(lab, &format!("event_seen:{name}"))
        .unwrap_or_else(|| panic!("missing event_seen:{name}"))
        .parse()
        .unwrap()
}

fn last_event_seq(lab: &Lab) -> i64 {
    lab.events()
        .last()
        .and_then(|e| e["seq"].as_i64())
        .expect("at least one event")
}

fn publish_version(lab: &Lab, dir: &Path, line: usize, text: &str, quiet: bool) -> String {
    lab.set_line(dir, "f.txt", line, text);
    let out = if quiet {
        lab.quiet(dir, &["publish"])
    } else {
        lab.ok(dir, &["publish"])
    };
    out["published"].as_str().unwrap().to_string()
}

fn tmp_names(lab: &Lab) -> Vec<String> {
    fs::read_dir(lab.data().join("tmp"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

fn release_pause(dir: &Path) {
    let _ = fs::remove_file(dir.join("reached"));
    fs::write(dir.join("go"), "").unwrap();
}

fn read_json_file(path: &Path) -> Value {
    let raw =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("missing {}: {e}", path.display()));
    serde_json::from_str(raw.trim()).unwrap_or_else(|e| panic!("bad json `{raw}`: {e}"))
}

fn exported_lock_paths(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<Value>>(raw.trim())
        .unwrap_or_else(|e| panic!("bad AIGIT_LOCKS `{raw}`: {e}"))
        .into_iter()
        .filter_map(|item| item["path"].as_str().map(str::to_string))
        .collect()
}

fn version_count(events: &[Value], commit: &str) -> usize {
    events
        .iter()
        .filter(|e| e["kind"] == "version" && e["data"]["version"] == commit)
        .count()
}

fn assert_strictly_increasing_seqs(events: &[Value]) {
    let seqs: Vec<i64> = events.iter().filter_map(|e| e["seq"].as_i64()).collect();
    assert!(
        seqs.windows(2).all(|w| w[0] < w[1]),
        "events out of order or duplicated: {seqs:?}"
    );
}

fn nested_publish_alpha_script(lab: &Lab, w2: &Path) -> String {
    format!(
        "[ \"$1\" = on-event ] || exit 9\n\
         echo hit >> '{calls}'\n\
         cat >> '{out}'\n\
         if [ ! -e '{entered}' ]; then\n\
           touch '{entered}'\n\
           n=0\n\
           while [ ! -e '{pub_go}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done\n\
           printf 'from-alpha\\n' > '{w2}/nested.txt'\n\
           '{aigit}' -C '{w2}' --json publish > '{pub_json}' || exit 5\n\
           touch '{published}'\n\
           n=0\n\
           while [ ! -e '{go}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done\n\
           touch '{done}'\n\
         fi",
        calls = lab.root.join("alpha-calls").display(),
        out = lab.root.join("alpha").display(),
        entered = lab.root.join("alpha-entered").display(),
        pub_go = lab.root.join("alpha-pub-go").display(),
        w2 = w2.display(),
        aigit = aigit_bin(),
        pub_json = lab.root.join("alpha-pub.json").display(),
        published = lab.root.join("alpha-published").display(),
        go = lab.root.join("alpha-go").display(),
        done = lab.root.join("alpha-done").display(),
    )
}

fn pre_land_probe_alpha_script(lab: &Lab, repo: &Path, w2: &Path) -> String {
    format!(
        "[ \"$1\" = on-event ] || exit 9\n\
         cat >> '{out}'\n\
         if [ ! -e '{once}' ]; then\n\
           touch '{once}'\n\
           printf '%s' \"${{AIGIT_LOCKS:-}}\" > '{locks}'\n\
           '{aigit}' -C '{repo}' --json queue wait 1 --timeout 10 > '{wait}' 2>&1 || true\n\
           '{aigit}' -C '{w2}' --json publish > '{pub_out}' 2>&1 || true\n\
         fi",
        out = lab.root.join("alpha").display(),
        once = lab.root.join("alpha-once").display(),
        locks = lab.root.join("alpha-locks.txt").display(),
        aigit = aigit_bin(),
        repo = repo.display(),
        wait = lab.root.join("alpha-wait.json").display(),
        w2 = w2.display(),
        pub_out = lab.root.join("alpha-pub.json").display(),
    )
}

#[test]
fn concurrent_peer_survives_single_subscriber_crash_and_restart_keeps_exact_cursors() {
    let lab = Lab::new("dispatch-peer-crash-restart");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    let (entered, go, done) = (
        lab.root.join("slow-entered"),
        lab.root.join("slow-go"),
        lab.root.join("slow-done"),
    );
    let slow_out = lab.root.join("slow");
    lab.plugin("slow", &barrier_script(&entered, &go, &done, &slow_out, 0));
    lab.quiet(&repo, &["plugin", "add", "slow", "--on-event"]);

    let initial_slow_seen = seen_seq(&lab, "slow");
    let v1 = publish_version(&lab, &dir, 2, "v1", true);

    std::thread::scope(|scope| {
        let slow_worker = scope.spawn(|| lab.quiet(&repo, &["plugin", "run"]));
        lab.wait_until("slow pauses on v1", || entered.exists());
        assert_eq!(seen_seq(&lab, "slow"), initial_slow_seen);
        let slow_tmps: Vec<String> = tmp_names(&lab)
            .into_iter()
            .filter(|n| n.starts_with("event-p-slow-"))
            .collect();
        assert!(!slow_tmps.is_empty(), "{:?}", tmp_names(&lab));

        // Add `fast` while `slow` holds its lock, confirm v2 in its own `plugin run`,
        // then crash a separate `plugin run` on v3 before confirmation.
        keeper(&lab, "fast");
        let v2 = publish_version(&lab, &dir, 3, "v2", true);
        let v2_seq = last_event_seq(&lab);
        let ok_fast = lab.quiet(&repo, &["plugin", "run"]);
        assert_eq!(ok_fast["running"], true, "{ok_fast}");
        assert_eq!(seen_seq(&lab, "fast"), v2_seq);

        let v3 = publish_version(&lab, &dir, 4, "v3", true);
        let crashed = lab.run(
            &repo,
            &["plugin", "run"],
            &[
                ("AIGIT_NO_RUNNER", "1"),
                ("AIGIT_FAILPOINT", "tell_before_confirm"),
            ],
            None,
        );
        assert_eq!(crashed.code, 86, "{} {}", crashed.out, crashed.err);
        assert!(!done.exists(), "slow must stay unaffected by fast's crash");
        assert_eq!(seen_seq(&lab, "fast"), v2_seq, "fast cursor must not move");
        assert_eq!(seen_seq(&lab, "slow"), initial_slow_seen);

        // Plant an orphan scratch file for `fast`, publish v4, and restart `fast`.
        let fast_orphan = lab
            .data()
            .join("tmp")
            .join("event-p-fast-66617374-99999.in");
        fs::write(&fast_orphan, "orphan").unwrap();
        let v4 = publish_version(&lab, &dir, 5, "v4", true);
        let v4_seq = last_event_seq(&lab);

        let recovered = lab.quiet(&repo, &["plugin", "run"]);
        assert_eq!(recovered["running"], true, "{recovered}");
        assert!(recovered["told"].get("aigit-slow").is_none(), "{recovered}");
        assert_eq!(seen_seq(&lab, "fast"), v4_seq);
        assert!(!fast_orphan.exists(), "fast restart must sweep own orphan");
        for name in &slow_tmps {
            assert!(lab.data().join("tmp").join(name).exists(), "{name}");
        }
        assert!(!done.exists(), "slow must still be paused");

        fs::write(&go, "").unwrap();
        let slow_res = slow_worker.join().unwrap();
        assert_eq!(slow_res["running"], false, "{slow_res}");
        lab.wait_until("slow catches up through v4", || {
            has_version(&kept(&lab, "slow"), &v4)
        });
        wait_all_event_locks_free(&lab);

        assert_eq!(seen_seq(&lab, "slow"), v4_seq);
        assert_eq!(seen_seq(&lab, "fast"), v4_seq);
        let (slow_ev, fast_ev) = (kept(&lab, "slow"), kept(&lab, "fast"));
        assert_strictly_increasing_seqs(&slow_ev);
        for v in [&v1, &v2, &v3, &v4] {
            assert_eq!(version_count(&slow_ev, v), 1, "slow dupes for {v}");
        }
        assert_eq!(version_count(&fast_ev, &v2), 1);
        assert_eq!(
            version_count(&fast_ev, &v3),
            2,
            "only unconfirmed v3 retried"
        );
        assert_eq!(version_count(&fast_ev, &v4), 1);
        assert!(tmp_names(&lab).is_empty(), "{:?}", tmp_names(&lab));
    });
}

#[test]
fn reinstall_same_name_before_invoke_skips_stale_batch_and_delivers_only_post_readd() {
    let lab = Lab::new("dispatch-reinstall-pre-invoke");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    let old_log = lab.root.join("p-old");
    let new_log = lab.root.join("p-new");
    lab.plugin("p", &format!("cat >> '{}'", old_log.display()));
    lab.quiet(&repo, &["plugin", "add", "p", "--on-event"]);

    let v1 = publish_version(&lab, &dir, 2, "v1-before-remove", true);
    let pause_dir = lab.root.join("pause-tell");
    fs::create_dir_all(&pause_dir).unwrap();
    let pause_spec = format!("tell={}", pause_dir.display());

    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            lab.run(
                &repo,
                &["plugin", "run"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_PAUSE", &pause_spec)],
                None,
            )
        });
        lab.wait_until("worker pauses before invoking p", || {
            pause_dir.join("reached").exists()
        });

        lab.quiet(&repo, &["plugin", "remove", "p", "--on-event"]);
        let v2 = publish_version(&lab, &dir, 3, "v2-while-removed", true);
        lab.plugin("p", &format!("cat >> '{}'", new_log.display()));
        lab.quiet(&repo, &["plugin", "add", "p", "--on-event"]);
        let v3 = publish_version(&lab, &dir, 4, "v3-after-readd", true);

        release_pause(&pause_dir);
        lab.wait_until("worker finishes or reaches tell for v3", || {
            if pause_dir.join("reached").exists() {
                release_pause(&pause_dir);
            }
            worker.is_finished()
        });
        let ran = worker.join().unwrap();
        assert_eq!(ran.code, 0, "{} {}", ran.out, ran.err);

        let (old_ev, new_ev) = (kept(&lab, "p-old"), kept(&lab, "p-new"));
        assert!(old_ev.is_empty(), "old handler must not run: {old_ev:?}");
        assert!(
            !has_version(&new_ev, &v1),
            "stale pre-remove v1: {new_ev:?}"
        );
        assert!(!has_version(&new_ev, &v2), "removed-period v2: {new_ev:?}");
        assert!(
            has_version(&new_ev, &v3),
            "missing post-readd v3: {new_ev:?}"
        );
        assert_strictly_increasing_seqs(&new_ev);
        assert_eq!(seen_seq(&lab, "p"), last_event_seq(&lab));
        assert!(listed(&lab, "p")["failed"].is_null());
    });
    wait_all_event_locks_free(&lab);
}

#[test]
fn control_tell_pause_without_reinstall_delivers_initial_and_subsequent_batches() {
    let ctrl = Lab::new("dispatch-tell-pause-control");
    let crepo = ctrl.repo();
    let cdir = work(&ctrl, "a", 2);
    keeper(&ctrl, "p");
    let cv1 = publish_version(&ctrl, &cdir, 2, "cv1", true);
    let cpause = ctrl.root.join("pause-ctrl");
    fs::create_dir_all(&cpause).unwrap();
    let cspec = format!("tell={}", cpause.display());

    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            ctrl.run(
                &crepo,
                &["plugin", "run"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_PAUSE", &cspec)],
                None,
            )
        });
        ctrl.wait_until("control worker reaches tell", || {
            cpause.join("reached").exists()
        });
        let cv2 = publish_version(&ctrl, &cdir, 3, "cv2", true);
        release_pause(&cpause);
        ctrl.wait_until("control worker delivers both batches", || {
            if cpause.join("reached").exists() {
                release_pause(&cpause);
            }
            worker.is_finished()
        });
        let ran = worker.join().unwrap();
        assert_eq!(ran.code, 0, "{} {}", ran.out, ran.err);
        let got = kept(&ctrl, "p");
        assert!(has_version(&got, &cv1) && has_version(&got, &cv2));
        assert_strictly_increasing_seqs(&got);
        assert_eq!(seen_seq(&ctrl, "p"), last_event_seq(&ctrl));
    });
    wait_all_event_locks_free(&ctrl);
}

#[test]
fn delayed_succeeding_retry_cannot_overwrite_reinstalled_same_name_cursor() {
    let lab = Lab::new("dispatch-reinstall-retry-ok");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.eventRetry", "3600"]);
    let dir = work(&lab, "a", 2);
    let (old_out, new_out) = (lab.root.join("p-old"), lab.root.join("p-new"));
    let (entered, go, done) = (
        lab.root.join("p-entered"),
        lab.root.join("p-go"),
        lab.root.join("p-done"),
    );

    lab.plugin("p", "exit 3");
    lab.quiet(&repo, &["plugin", "add", "p", "--on-event"]);
    let v1 = publish_version(&lab, &dir, 2, "v1", true);
    lab.quiet(&repo, &["plugin", "run"]);
    assert_eq!(listed(&lab, "p")["failed"]["tries"], 1);

    lab.plugin("p", &barrier_script(&entered, &go, &done, &old_out, 0));
    lab.git(&repo, &["config", "aigit.eventRetry", "0"]);

    std::thread::scope(|scope| {
        let retry_worker = scope.spawn(|| lab.quiet(&repo, &["plugin", "run"]));
        lab.wait_until("retry attempt 2 pauses in barrier", || entered.exists());

        // Remove and re-add with NO event in between, then publish v2 with runner enabled.
        lab.git(&repo, &["config", "aigit.eventRetry", "3600"]);
        lab.quiet(&repo, &["plugin", "remove", "p", "--on-event"]);
        lab.plugin("p", &format!("cat >> '{}'", new_out.display()));
        lab.quiet(&repo, &["plugin", "add", "p", "--on-event"]);
        let v2 = publish_version(&lab, &dir, 3, "v2-fresh", false);

        fs::write(&go, "").unwrap();
        let res = retry_worker.join().unwrap();
        assert_eq!(res["running"], false, "{res}");

        let new_ev = kept(&lab, "p-new");
        assert!(!has_version(&new_ev, &v1), "old v1 leaked: {new_ev:?}");
        assert!(
            has_version(&new_ev, &v2),
            "post-readd v2 missing: {new_ev:?}"
        );
        assert_eq!(seen_seq(&lab, "p"), last_event_seq(&lab));
        assert!(listed(&lab, "p")["failed"].is_null());
        assert_eq!(listed(&lab, "p")["behind"], 0);
    });
    wait_all_event_locks_free(&lab);
}

#[test]
fn nested_publish_kicks_detached_peer_without_leaking_caller_lock() {
    let lab = Lab::new("dispatch-nested-kick-peer");
    let repo = lab.repo();
    let w1 = work(&lab, "w1", 2);
    let w2 = lab.connect("w2");

    lab.plugin("alpha", &nested_publish_alpha_script(&lab, &w2));
    lab.quiet(&repo, &["plugin", "add", "alpha", "--on-event"]);

    let v1 = publish_version(&lab, &w1, 2, "v1", false);
    lab.wait_until("alpha enters callback on v1", || {
        lab.root.join("alpha-entered").exists()
    });

    // Add `beta` while `alpha` holds its lock: only a detached `plugin run` kicked
    // by `alpha`'s nested `publish` can deliver v2 to `beta` before `alpha` exits.
    let beta_locks = lab.root.join("beta-locks.log");
    let beta_script = format!(
        "[ \"$1\" = on-event ] || exit 9\n\
         printf '%s\\n' \"${{AIGIT_LOCKS:-}}\" >> '{}'\n\
         cat >> '{}'",
        beta_locks.display(),
        lab.root.join("beta").display(),
    );
    lab.plugin("beta", &beta_script);
    lab.quiet(&repo, &["plugin", "add", "beta", "--on-event"]);

    fs::write(lab.root.join("alpha-pub-go"), "").unwrap();
    lab.wait_until("alpha finishes nested publish", || {
        lab.root.join("alpha-published").exists()
    });
    let v2 = read_json_file(&lab.root.join("alpha-pub.json"))["published"]
        .as_str()
        .unwrap()
        .to_string();

    lab.wait_until(
        "beta receives v2 via detached kick while alpha paused",
        || has_version(&kept(&lab, "beta"), &v2),
    );
    assert!(!lab.root.join("alpha-done").exists());
    assert_eq!(
        fs::read_to_string(lab.root.join("alpha-calls"))
            .unwrap()
            .lines()
            .count(),
        1,
        "alpha must not be re-entered concurrently"
    );

    let beta_env = fs::read_to_string(&beta_locks).unwrap();
    let paths = exported_lock_paths(beta_env.lines().next().expect("beta lock line"));
    assert!(paths.iter().any(|p| p.contains("p-beta-")), "{paths:?}");
    assert!(!paths.iter().any(|p| p.contains("p-alpha-")), "{paths:?}");
    assert!(
        !paths
            .iter()
            .any(|p| Path::new(p).file_name() == Some("event.lock".as_ref())),
        "{paths:?}"
    );

    fs::write(lab.root.join("alpha-go"), "").unwrap();
    lab.wait_until("alpha receives v2 after unlock", || {
        has_version(&kept(&lab, "alpha"), &v2)
    });
    wait_all_event_locks_free(&lab);

    let a_ev = kept(&lab, "alpha");
    assert_strictly_increasing_seqs(&a_ev);
    assert!(has_version(&a_ev, &v1) && has_version(&a_ev, &v2));
    assert_eq!(seen_seq(&lab, "alpha"), seen_seq(&lab, "beta"));
}

#[test]
fn pre_land_nested_plugin_run_inherits_runner_lock_without_leaking_sibling_locks() {
    let lab = Lab::new("dispatch-preland-nested-plugin-run");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.hookTimeout", "15"]);
    let (w1, w2) = (work(&lab, "w1", 2), work(&lab, "w2", 3));

    lab.plugin("alpha", &pre_land_probe_alpha_script(&lab, &repo, &w2));
    lab.quiet(&repo, &["plugin", "add", "alpha", "--on-event"]);
    let beta_script = format!(
        "[ \"$1\" = on-event ] || exit 9\n\
         cat >> '{out}'\n\
         if [ ! -e '{once}' ]; then\n\
           touch '{once}'\n\
           printf '%s' \"${{AIGIT_LOCKS:-}}\" > '{locks}'\n\
         fi",
        out = lab.root.join("beta").display(),
        once = lab.root.join("beta-once").display(),
        locks = lab.root.join("beta-locks.txt").display(),
    );
    lab.plugin("beta", &beta_script);
    lab.quiet(&repo, &["plugin", "add", "beta", "--on-event"]);

    let nested_run = lab.root.join("preland-plugin-run.json");
    lab.hook(&format!(
        "cat > /dev/null\n\
         '{aigit}' -C '{}' --json plugin run > '{}' 2>&1 || exit 7\n\
         exit 0",
        repo.display(),
        nested_run.display(),
        aigit = aigit_bin(),
    ));

    let started = Instant::now();
    assert!(landed(&lab.ok(&w1, &["land"])));
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "nested queue wait must fail fast, took {:?}",
        started.elapsed()
    );
    lab.settle();
    wait_all_event_locks_free(&lab);

    assert_eq!(read_json_file(&nested_run)["ok"], true);
    let wait_res = read_json_file(&lab.root.join("alpha-wait.json"));
    assert_eq!(wait_res["error"], "nested", "{wait_res}");
    assert!(
        wait_res["message"]
            .as_str()
            .unwrap_or("")
            .contains("runner.lock"),
        "{wait_res}"
    );
    let pub_res = read_json_file(&lab.root.join("alpha-pub.json"));
    assert_eq!(pub_res["ok"], true, "{pub_res}");
    let v_nested = pub_res["published"].as_str().unwrap().to_string();

    let alpha_paths =
        exported_lock_paths(&fs::read_to_string(lab.root.join("alpha-locks.txt")).unwrap());
    let beta_paths =
        exported_lock_paths(&fs::read_to_string(lab.root.join("beta-locks.txt")).unwrap());
    assert!(alpha_paths.iter().any(|p| p.ends_with("runner.lock")));
    assert!(alpha_paths.iter().any(|p| p.contains("p-alpha-")));
    assert!(!alpha_paths.iter().any(|p| p.contains("p-beta-")));
    assert!(beta_paths.iter().any(|p| p.ends_with("runner.lock")));
    assert!(beta_paths.iter().any(|p| p.contains("p-beta-")));
    assert!(!beta_paths.iter().any(|p| p.contains("p-alpha-")));

    lab.wait_until("both subscribers receive nested published version", || {
        has_version(&kept(&lab, "alpha"), &v_nested) && has_version(&kept(&lab, "beta"), &v_nested)
    });
    wait_all_event_locks_free(&lab);
    assert_eq!(kept(&lab, "alpha"), kept(&lab, "beta"));
    assert_strictly_increasing_seqs(&kept(&lab, "alpha"));
}
