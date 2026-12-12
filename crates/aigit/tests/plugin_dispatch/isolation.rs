//! Scratch-file isolation, `hooks/on-event` vs `aigit-hook` identity encoding,
//! callback recursion / `AIGIT_LOCKS` isolation, and upgrade compatibility.
use crate::common::{AIGIT, Lab};
use crate::{barrier_script, has_version, keeper, kept, listed, wait_all_event_locks_free, work};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn tmp_names(lab: &Lab) -> Vec<String> {
    fs::read_dir(lab.data().join("tmp"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

fn hook_barrier_script(entered: &Path, go: &Path, done: &Path, out: &Path) -> String {
    format!(
        "if [ ! -e '{entered}' ]; then\n\
           touch '{entered}'\n\
           n=0\n\
           while [ ! -e '{go}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done\n\
           touch '{done}'\n\
         fi\n\
         cat >> '{out}'",
        entered = entered.display(),
        go = go.display(),
        done = done.display(),
        out = out.display(),
    )
}

#[test]
fn cross_subscriber_temp_files_and_hook_identity_are_isolated() {
    let lab = Lab::new("dispatch-tmp-isolation");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);

    // Install BOTH `hooks/on-event` (name "") and plugin literally named "hook".
    let entered = lab.root.join("hookfile-entered");
    let go = lab.root.join("hookfile-go");
    let done = lab.root.join("hookfile-done");
    let hookfile_log = lab.root.join("hookfile");
    lab.hook_at(
        "on-event",
        &hook_barrier_script(&entered, &go, &done, &hookfile_log),
    );
    keeper(&lab, "hook");
    keeper(&lab, "fast");
    // Notice `hooks/on-event` before batch 1.
    lab.quiet(&repo, &["ls"]);

    let v1 = lab.ok(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    lab.wait_until("hooks/on-event pauses and peers get v1", || {
        entered.exists()
            && has_version(&kept(&lab, "hook"), &v1)
            && has_version(&kept(&lab, "fast"), &v1)
    });

    // While `hooks/on-event` is running, its `tmp/event-hook-*.in` must exist.
    let active_hook_tmps: Vec<String> = tmp_names(&lab)
        .into_iter()
        .filter(|n| n.starts_with("event-hook-"))
        .collect();
    assert!(
        !active_hook_tmps.is_empty(),
        "expected active event-hook-* temp files, saw: {:?}",
        tmp_names(&lab)
    );

    // Plant an orphan temp file belonging ONLY to `fast` (token `p-fast-66617374`).
    let fast_orphan = lab
        .data()
        .join("tmp")
        .join("event-p-fast-66617374-99999.in");
    fs::write(&fast_orphan, "orphan").unwrap();

    // Publish batch 2: `hook` and `fast` must run independently, sweeping ONLY their own orphans
    // and NEVER deleting `hooks/on-event`'s active temp files.
    lab.set_line(&dir, "f.txt", 3, "v2");
    let v2 = lab.ok(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    lab.wait_until(
        "aigit-hook and fast get v2 while hooks/on-event paused",
        || has_version(&kept(&lab, "hook"), &v2) && has_version(&kept(&lab, "fast"), &v2),
    );
    assert!(!done.exists(), "hooks/on-event must still be paused");
    assert!(
        !fast_orphan.exists(),
        "fast's own orphan temp file must be swept"
    );
    for name in &active_hook_tmps {
        assert!(
            lab.data().join("tmp").join(name).exists(),
            "peer delivery deleted active temp file {name} of hooks/on-event"
        );
    }

    // Release `hooks/on-event`: finishes cleanly and leaves `tmp/` empty.
    fs::write(&go, "").unwrap();
    lab.wait_until("hooks/on-event catches up through v2", || {
        has_version(&kept(&lab, "hookfile"), &v2)
    });
    wait_all_event_locks_free(&lab);
    assert_eq!(kept(&lab, "hookfile"), kept(&lab, "hook"));
    assert_eq!(kept(&lab, "hook"), kept(&lab, "fast"));
    assert!(
        tmp_names(&lab).is_empty(),
        "tmp/ must be empty after delivery: {:?}",
        tmp_names(&lab)
    );
}

#[test]
fn callback_does_not_spawn_recursive_worker_when_all_busy() {
    let lab = Lab::new("dispatch-no-recursive-kick");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    let once = lab.root.join("published-once");
    let solo_log = lab.root.join("solo");
    let script = format!(
        "[ \"$1\" = on-event ] || exit 9\n\
         cat >> '{log}'\n\
         if [ ! -e '{once}' ]; then\n\
           touch '{once}'\n\
           printf 'from-callback\\n' > '{dir}/cb.txt'\n\
           '{aigit}' -C '{dir}' publish >/dev/null || exit 5\n\
         fi",
        log = solo_log.display(),
        once = once.display(),
        dir = dir.display(),
        aigit = AIGIT,
    );
    lab.plugin("solo", &script);
    lab.quiet(&repo, &["plugin", "add", "solo", "--on-event"]);

    lab.quiet(&dir, &["publish"]);
    lab.quiet(&repo, &["plugin", "run"]);
    wait_all_event_locks_free(&lab);

    let got = kept(&lab, "solo");
    let versions: Vec<&Value> = got.iter().filter(|e| e["kind"] == "version").collect();
    assert_eq!(
        versions.len(),
        2,
        "holder must deliver both initial and callback-published versions: {got:?}"
    );
    assert!(
        !lab.data().join("plugin.log").exists(),
        "no redundant detached plugin run should be spawned while sole subscriber is busy"
    );
}

#[test]
fn callback_exports_only_own_lock_and_nested_run_serves_idle_peer() {
    let lab = Lab::new("dispatch-nested-peer-free");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    let entered = lab.root.join("slow-entered");
    let go = lab.root.join("slow-go");
    let done = lab.root.join("slow-done");
    let locks_out = lab.root.join("slow-locks.txt");
    let nested_run_out = lab.root.join("nested-run.json");
    let slow_script = format!(
        "[ \"$1\" = on-event ] || exit 9\n\
         if [ ! -e '{entered}' ]; then\n\
           printf '%s' \"${{AIGIT_LOCKS:-}}\" > '{locks}'\n\
           touch '{entered}'\n\
           n=0\n\
           while [ ! -e '{go}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done\n\
           '{aigit}' -C '{repo}' --json plugin run > '{nested}' 2>&1 || true\n\
           touch '{done}'\n\
         fi\n\
         cat >> '{out}'",
        entered = entered.display(),
        locks = locks_out.display(),
        go = go.display(),
        aigit = AIGIT,
        repo = repo.display(),
        nested = nested_run_out.display(),
        done = done.display(),
        out = lab.root.join("slow").display(),
    );
    lab.plugin("slow", &slow_script);
    lab.quiet(&repo, &["plugin", "add", "slow", "--on-event"]);
    keeper(&lab, "fast");

    let v1 = lab.quiet(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    std::thread::scope(|scope| {
        let h = scope.spawn(|| lab.quiet(&repo, &["plugin", "run"]));
        lab.wait_until("slow pauses and fast finishes v1", || {
            entered.exists() && has_version(&kept(&lab, "fast"), &v1)
        });
        lab.set_line(&dir, "f.txt", 3, "v2");
        let v2 = lab.quiet(&dir, &["publish"])["published"]
            .as_str()
            .unwrap()
            .to_string();
        fs::write(&go, "").unwrap();
        let _ = h.join().unwrap();

        let locks_env = fs::read_to_string(&locks_out).unwrap();
        assert!(
            locks_env.contains("p-slow-"),
            "slow must export its own lock: {locks_env}"
        );
        assert!(
            !locks_env.contains("p-fast-"),
            "slow must NOT export sibling fast's lock: {locks_env}"
        );
        let nested: Value =
            serde_json::from_str(fs::read_to_string(&nested_run_out).unwrap().trim()).unwrap();
        assert_eq!(nested["ok"], true, "{nested}");
        assert_eq!(nested["running"], true, "{nested}");
        assert!(
            nested["told"]["aigit-fast"].as_u64().unwrap_or(0) >= 1,
            "nested plugin run inside slow must still deliver to idle fast: {nested}"
        );
        assert!(has_version(&kept(&lab, "fast"), &v2));
        assert!(has_version(&kept(&lab, "slow"), &v2));
    });
    wait_all_event_locks_free(&lab);
}

#[test]
fn legacy_event_lock_blocks_during_upgrade_and_preserves_cursors() {
    let lab = Lab::new("dispatch-upgrade-legacy-lock");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.eventRetry", "3600"]);
    let dir = work(&lab, "a", 2);
    keeper(&lab, "watch");
    lab.plugin("flaky", "exit 2");
    lab.quiet(&repo, &["plugin", "add", "flaky", "--on-event"]);

    // Establish real `event_seen:watch` and `event_failed:flaky` cursors before simulated upgrade.
    let v1 = lab.quiet(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    lab.quiet(&repo, &["plugin", "run"]);
    assert!(has_version(&kept(&lab, "watch"), &v1));
    assert_eq!(listed(&lab, "flaky")["failed"]["tries"], 1);

    // Hold legacy `event.lock` as a pre-upgrade `plugin run` would.
    let legacy = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lab.data().join("event.lock"))
        .unwrap();
    legacy.lock().unwrap();

    // Publish v2 with runner enabled: kick must NOT spawn while legacy event.lock is held.
    lab.set_line(&dir, "f.txt", 3, "v2-during-upgrade");
    let v2 = lab.ok(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let blocked = lab.quiet(&repo, &["plugin", "run"]);
    assert_eq!(blocked["running"], true, "{blocked}");
    assert_eq!(blocked["told"], json!({}), "{blocked}");
    assert!(
        !has_version(&kept(&lab, "watch"), &v2),
        "new plugin run must wait while legacy event.lock is held"
    );
    assert!(
        !lab.data().join("plugin.log").exists(),
        "kick must not spawn while legacy event.lock is held"
    );

    // Release legacy lock: new delivery seamlessly continues from existing cursors & backoff.
    drop(legacy);
    let resumed = lab.quiet(&repo, &["plugin", "run"]);
    assert_eq!(resumed["running"], false, "{resumed}");
    assert!(has_version(&kept(&lab, "watch"), &v2));
    assert_eq!(
        listed(&lab, "flaky")["failed"]["tries"],
        1,
        "existing backoff record must be preserved across upgrade"
    );
    wait_all_event_locks_free(&lab);
}

#[test]
fn new_delivery_blocks_concurrent_legacy_exclusive_event_lock() {
    let lab = Lab::new("dispatch-new-blocks-legacy");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    let entered = lab.root.join("slow-entered");
    let go = lab.root.join("slow-go");
    let done = lab.root.join("slow-done");
    let out = lab.root.join("slow");
    lab.plugin("slow", &barrier_script(&entered, &go, &done, &out, 0));
    lab.quiet(&repo, &["plugin", "add", "slow", "--on-event"]);

    lab.quiet(&dir, &["publish"]);
    std::thread::scope(|scope| {
        let h = scope.spawn(|| lab.quiet(&repo, &["plugin", "run"]));
        lab.wait_until("new plugin run pauses inside slow callback", || {
            entered.exists()
        });

        let legacy_file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lab.data().join("event.lock"))
            .unwrap();
        let blocked = legacy_file.try_lock().is_err();
        drop(legacy_file);

        fs::write(&go, "").unwrap();
        let _ = h.join().unwrap();
        assert!(
            blocked,
            "legacy exclusive event.lock must NOT succeed while new delivery is active"
        );
    });
    wait_all_event_locks_free(&lab);
}

#[test]
fn upgrade_dry_run_is_readonly_and_refuses_held_subscriber_lock() {
    let lab = Lab::new("dispatch-upgrade-dynamic-lock");
    let repo = lab.repo();
    // Dress minimal format-2 schema so `init --upgrade --dry-run` succeeds when idle.
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE landings(
           main_commit TEXT PRIMARY KEY, change_id TEXT NOT NULL, version TEXT NOT NULL,
           created INTEGER NOT NULL, name TEXT, email TEXT, machine TEXT, machine_id TEXT, agent TEXT);
         CREATE TABLE reverted(landing TEXT PRIMARY KEY, main_commit TEXT NOT NULL, created INTEGER NOT NULL);
         ALTER TABLE queue ADD COLUMN intent TEXT;
         ALTER TABLE trunk_landings ADD COLUMN reverted_intent TEXT;
         UPDATE meta SET value='2' WHERE key='format';",
    )
    .unwrap();
    drop(db);

    // Control: `--dry-run` with absent `event-locks/` stays strictly read-only.
    let dry_ok = lab.run(
        &repo,
        &["init", "--upgrade", "--dry-run"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(dry_ok.code, 0, "{} {}", dry_ok.out, dry_ok.err);
    assert!(
        !lab.data().join("event-locks").exists(),
        "--dry-run must never create event-locks/"
    );

    // Create and hold a per-subscriber lock under `event-locks/`: BOTH `--dry-run`
    // and real `--upgrade` must fail with `error == "locked"` naming the lock cleanly.
    let locks_dir = lab.data().join("event-locks");
    fs::create_dir_all(&locks_dir).unwrap();
    let sub_lock_path = locks_dir.join("p-watch-7761746368.event.lock");
    let held = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&sub_lock_path)
        .unwrap();
    held.lock().unwrap();

    for args in [
        &["init", "--upgrade", "--dry-run"][..],
        &["init", "--upgrade"][..],
    ] {
        let res = lab.run(&repo, args, &[("AIGIT_NO_RUNNER", "1")], None);
        assert_ne!(
            res.code, 0,
            "expected locked error for {args:?}: {}",
            res.out
        );
        assert_eq!(res.json["error"], "locked", "{}", res.out);
        assert_eq!(
            res.json["data"]["lock"], "event-locks/p-watch-7761746368.event.lock",
            "{}",
            res.out
        );
    }
    drop(held);
}

#[test]
fn lab_wait_idle_waits_for_dynamic_event_lock_without_scanning_absent_dir() {
    let lab = Lab::new("dispatch-wait-idle-dynamic");
    // Absent `event-locks/` returns immediately without creating the directory.
    lab.wait_idle();
    assert!(!lab.data().join("event-locks").exists());

    let locks_dir = lab.data().join("event-locks");
    fs::create_dir_all(&locks_dir).unwrap();
    let lock_path = locks_dir.join("p-demo-64656d6f.event.lock");
    let held = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    held.lock().unwrap();

    let released = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = released.clone();
    let h = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(60));
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(held);
    });
    lab.wait_idle();
    assert!(
        released.load(std::sync::atomic::Ordering::SeqCst),
        "Lab::wait_idle returned before dynamic event lock was released"
    );
    h.join().unwrap();
}

#[test]
fn concurrent_remove_of_busy_subscriber_preserves_running_temp_files() {
    let lab = Lab::new("dispatch-remove-busy-tmp");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    let entered = lab.root.join("p-entered");
    let go = lab.root.join("p-go");
    let done = lab.root.join("p-done");
    let out = lab.root.join("p");
    lab.plugin("p", &barrier_script(&entered, &go, &done, &out, 0));
    lab.quiet(&repo, &["plugin", "add", "p", "--on-event"]);

    lab.quiet(&dir, &["publish"]);
    std::thread::scope(|scope| {
        let h = scope.spawn(|| lab.quiet(&repo, &["plugin", "run"]));
        lab.wait_until("p pauses inside callback", || entered.exists());

        let active: Vec<String> = tmp_names(&lab)
            .into_iter()
            .filter(|n| n.starts_with("event-p-p-"))
            .collect();
        assert!(!active.is_empty(), "{:?}", tmp_names(&lab));

        // Removing p while callback runs must NOT delete its active temp files.
        lab.quiet(&repo, &["plugin", "remove", "p", "--on-event"]);
        for name in &active {
            assert!(
                lab.data().join("tmp").join(name).exists(),
                "plugin remove deleted active temp file {name}"
            );
        }

        fs::write(&go, "").unwrap();
        let _ = h.join().unwrap();
    });
    wait_all_event_locks_free(&lab);
    assert!(tmp_names(&lab).is_empty(), "{:?}", tmp_names(&lab));
}
