//! Additional format 1 -> format 3 upgrade cases (post-upgrade operations,
//! refusal/rollback paths, interrupted recovery, and K-16/K-08).
use crate::common::{Lab, write_exec};
use crate::{Fixture, cli_db_map, db_snapshot};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs::{self, File};

#[test]
fn upgraded_center_continues_working_events_and_plugin_cursor() {
    let fx = Fixture::unpack("upgrade-work");
    let repo = fx.lab.repo();
    let last_seq = fx.meta["last_event_seq"].as_i64().unwrap();
    fx.lab.quiet(&repo, &["init", "--upgrade"]);

    let delivered_log = fx.lab.root.join("echo-events.log");
    write_exec(
        &fx.lab.root.join("bin/aigit-echo"),
        &format!(
            "#!/bin/sh\ncat >> '{}'\nprintf '\\n' >> '{}'\n",
            delivered_log.display(),
            delivered_log.display()
        ),
    );
    fx.lab.write(&fx.wt1, "wip.txt", "updated after upgrade\n");
    fx.lab.quiet(&fx.wt1, &["publish"]);
    let land = fx
        .lab
        .quiet(&fx.wt1, &["land", "-m", "post-upgrade land", "--no-wait"]);
    assert_eq!(land["entry"]["state"], "landed");
    fx.lab.quiet(&fx.wt1, &["sync"]);
    assert_eq!(fx.lab.on_main("wip.txt"), "updated after upgrade");

    let landing1 = fx.meta["landing1"].as_str().unwrap();
    let rev = fx.lab.quiet(
        &repo,
        &["revert", landing1, "-m", "revert pre-upgrade", "--no-wait"],
    );
    assert_eq!(rev["entry"]["state"], "landed");
    assert_eq!(fx.lab.on_main("a.txt"), "base a");

    let evs = fx
        .lab
        .quiet(&repo, &["events", "--since", &last_seq.to_string()]);
    assert_eq!(evs["events"][0]["seq"].as_i64(), Some(last_seq + 1));

    let _ = fx
        .lab
        .run(&repo, &["plugin", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
    let seqs: Vec<i64> = fs::read_to_string(&delivered_log)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).unwrap()["seq"].as_i64())
        .collect();
    assert!(
        !seqs.is_empty() && seqs[0] == last_seq + 1 && seqs.iter().all(|&s| s > last_seq),
        "{seqs:?}"
    );
}

#[test]
fn upgrade_refuses_active_queue_held_lock_and_invalid_centers() {
    let fx1 = Fixture::unpack("upgrade-active-queue");
    let db_path = fx1.lab.data().join("state.db");
    Connection::open(&db_path)
        .unwrap()
        .execute(
            "INSERT INTO queue(change_id, version, message, state, reason, detail, attempts, enqueued, updated, kind)
             VALUES('c', 'v', 'pending', 'waiting', 'hook', '{}', 1, 100, 100, 'land')",
            [],
        )
        .unwrap();
    for args in [
        &["init", "--upgrade", "--dry-run"][..],
        &["init", "--upgrade"][..],
    ] {
        let r = fx1
            .lab
            .run(&fx1.lab.repo(), args, &[("AIGIT_NO_RUNNER", "1")], None);
        assert_ne!(r.code, 0);
        assert_eq!(r.json["error"], "active_queue");
        assert!(
            r.json["message"]
                .as_str()
                .unwrap()
                .contains("先用旧版程序把队列排空或取消（aigit queue ls）")
        );
    }
    let db = Connection::open(&db_path).unwrap();
    assert_eq!(
        db.query_row::<i64, _, _>(
            "SELECT COUNT(*) FROM queue WHERE state='waiting'",
            [],
            |r| r.get(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(
        db.query_row::<String, _, _>("SELECT value FROM meta WHERE key='format'", [], |r| r
            .get(0))
            .unwrap(),
        "1"
    );
    drop(db);

    let fx2 = Fixture::unpack("upgrade-locked");
    let lock_file = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(fx2.lab.data().join("runner.lock"))
        .unwrap();
    lock_file.lock().unwrap();
    let locked = fx2.lab.run(
        &fx2.lab.repo(),
        &["init", "--upgrade"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_ne!(locked.code, 0);
    assert_eq!(locked.json["error"], "locked");
    assert!(
        locked.json["message"]
            .as_str()
            .unwrap()
            .contains("runner.lock")
    );
    drop(lock_file);

    // Unknown format refused without touching DB; uninitialized repo refused cleanly.
    let fx3 = Fixture::unpack("upgrade-bad-format");
    Connection::open(fx3.lab.data().join("state.db"))
        .unwrap()
        .execute("UPDATE meta SET value='9' WHERE key='format'", [])
        .unwrap();
    let bad_fmt = fx3.lab.run(
        &fx3.lab.repo(),
        &["init", "--upgrade"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(bad_fmt.json["error"], "format");

    let empty = Lab::empty("upgrade-uninit");
    fs::create_dir_all(empty.repo()).unwrap();
    empty.git(&empty.repo(), &["init", "-q", "-b", "main"]);
    let no_center = empty.run(
        &empty.repo(),
        &["init", "--upgrade"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(no_center.json["error"], "not_initialized");
}

#[test]
fn upgrade_rolls_back_on_reconcile_mismatch_and_overwrites_stale_backup() {
    let fx1 = Fixture::unpack("upgrade-reconcile-fail");
    let db1 = fx1.lab.data().join("state.db");
    Connection::open(&db1)
        .unwrap()
        .execute(
            "DELETE FROM landings WHERE main_commit=?1",
            [fx1.meta["landing1"].as_str().unwrap()],
        )
        .unwrap();
    let bad = fx1.lab.run(
        &fx1.lab.repo(),
        &["init", "--upgrade"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_ne!(bad.code, 0);
    assert_eq!(bad.json["error"], "reconcile");
    let db = Connection::open(&db1).unwrap();
    assert_eq!(
        db.query_row::<String, _, _>("SELECT value FROM meta WHERE key='format'", [], |r| r
            .get(0))
            .unwrap(),
        "1"
    );
    assert!(
        db.query_row::<bool, _, _>(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='origins')",
            [],
            |r| r.get(0)
        )
        .unwrap()
    );
    drop(db);

    // Existing stale backup while still format 1 is cleanly overwritten.
    let fx2 = Fixture::unpack("upgrade-stale-backup");
    let backup = fx2.lab.data().join("state.db.format1");
    fs::write(&backup, b"stale partial backup").unwrap();
    fx2.lab.quiet(&fx2.lab.repo(), &["init", "--upgrade"]);
    let bfmt: String = Connection::open(&backup)
        .unwrap()
        .query_row("SELECT value FROM meta WHERE key='format'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(bfmt, "1");
}

#[test]
fn upgrade_handles_user_and_chained_hooks_and_unmapped_reason() {
    let fx1 = Fixture::unpack("upgrade-user-hook");
    let hook_path = fx1.lab.repo().join(".git/hooks/reference-transaction");
    let custom = "#!/bin/sh\necho user-custom-ref-tx\n";
    write_exec(&hook_path, custom);
    Connection::open(fx1.lab.data().join("state.db"))
        .unwrap()
        .execute(
            "INSERT INTO queue(change_id, version, message, state, reason, detail, attempts, enqueued, updated, kind)
             VALUES('c_mm', 'v_mm', 'retry cap', 'rejected', 'main_moved', '{\"infra\":true,\"message\":\"moved\"}', 20, 100, 120, 'land')",
            [],
        )
        .unwrap();
    let up = fx1.lab.quiet(&fx1.lab.repo(), &["init", "--upgrade"]);
    assert_eq!(fs::read_to_string(&hook_path).unwrap(), custom);
    let hook_step = up["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "hooks_and_init")
        .unwrap();
    assert!(hook_step["detail"].as_str().unwrap().contains("保留不动"));
    assert_eq!(up["unmapped"][0]["reason"], "main_moved");
    let q = fx1.lab.quiet(&fx1.lab.repo(), &["queue", "ls", "--all"]);
    assert!(
        q["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["reason"] == "main_moved")
    );

    let fx2 = Fixture::unpack("upgrade-chained-hook");
    let hooks_dir = fx2.lab.repo().join(".git/hooks");
    let orig_body = "#!/bin/sh\necho restored-orig\n";
    write_exec(
        &hooks_dir.join("reference-transaction.aigit-orig"),
        orig_body,
    );
    let chained = "#!/bin/sh\n# aigit-moved-hook\nrc=0\ninput=$(cat)\ncase \"$0\" in\n  */*) hook_dir=\"${0%/*}\" ;;\n  *) hook_dir=\".\" ;;\nesac\norig=\"$hook_dir/\"'reference-transaction.aigit-orig'\nprintf '%s\\n' \"$input\" | aigit main-hook --moved || true\nexit \"$rc\"\n";
    write_exec(&hooks_dir.join("reference-transaction"), chained);
    fx2.lab.git(
        &fx2.lab.repo(),
        &[
            "config",
            "--local",
            "aigit.mainHookChained",
            "reference-transaction",
        ],
    );
    fx2.lab.quiet(&fx2.lab.repo(), &["init", "--upgrade"]);
    assert_eq!(
        fs::read_to_string(hooks_dir.join("reference-transaction")).unwrap(),
        orig_body
    );
    assert!(!hooks_dir.join("reference-transaction.aigit-orig").exists());
    assert_eq!(
        fx2.lab.git(
            &fx2.lab.repo(),
            &["config", "--local", "aigit.mainHookChained"]
        ),
        "none"
    );
}

#[test]
fn interrupted_upgrade_after_steps_2_3_4_recovers_to_identical_state() {
    let reference = Fixture::unpack("upgrade-ref");
    reference
        .lab
        .quiet(&reference.lab.repo(), &["init", "--upgrade"]);
    let ref_db = db_snapshot(&reference.lab.data().join("state.db"));
    let ref_cli = cli_db_map(&reference.lab.data());
    let ref_ls = reference.lab.quiet(&reference.lab.repo(), &["ls", "--all"]);
    let ref_q = reference
        .lab
        .quiet(&reference.lab.repo(), &["queue", "ls", "--all"]);
    let ref_ev = reference
        .lab
        .quiet(&reference.lab.repo(), &["events", "--since", "0"]);

    for (fp, expect_f2_mid) in [
        ("upgrade_after_backup", false),
        ("upgrade_after_cli_meta", false),
        ("upgrade_after_db", true),
    ] {
        let fx = Fixture::unpack(&format!("upgrade-fp-{fp}"));
        let (repo, data) = (fx.lab.repo(), fx.lab.data());
        let cut = fx.lab.run(
            &repo,
            &["init", "--upgrade"],
            &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", fp)],
            None,
        );
        assert_eq!(cut.code, 86, "{fp}");
        assert!(data.join("state.db.format1").is_file(), "{fp}");
        let mid_fmt: String = Connection::open(data.join("state.db"))
            .unwrap()
            .query_row("SELECT value FROM meta WHERE key='format'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(mid_fmt == "3", expect_f2_mid, "{fp}");
        // R-25: once `format=3` is committed (`upgrade_after_db`), obsolete hook
        // and retired local configs are already gone even without re-running `--upgrade`.
        if expect_f2_mid {
            assert!(
                !repo.join(".git/hooks/reference-transaction").exists(),
                "{fp}"
            );
            assert_eq!(
                fx.lab
                    .git_code(&repo, &["config", "--local", "--get", "aigit.landHere"])
                    .0,
                1,
                "{fp}"
            );
        }

        let resumed = fx.lab.quiet(&repo, &["init", "--upgrade"]);
        assert_eq!(resumed["to"], 3);
        assert!(!repo.join(".git/hooks/reference-transaction").exists());
        assert_eq!(
            fx.lab
                .git_code(&repo, &["config", "--local", "--get", "aigit.landHere"])
                .0,
            1
        );
        assert_eq!(db_snapshot(&data.join("state.db")), ref_db, "{fp}");
        assert_eq!(cli_db_map(&data), ref_cli, "{fp}");
        assert_eq!(fx.lab.quiet(&repo, &["ls", "--all"]), ref_ls);
        assert_eq!(fx.lab.quiet(&repo, &["queue", "ls", "--all"]), ref_q);
        assert_eq!(
            super::before_revert_cleanup(&fx, fx.lab.quiet(&repo, &["events", "--since", "0"])),
            super::before_revert_cleanup(&reference, ref_ev.clone())
        );
    }
}

fn setup_format1_side_and_pending(fx: &Fixture) -> (String, String, String, String) {
    let (repo, data) = (fx.lab.repo(), fx.lab.data());
    let main_before = fx.lab.git(&repo, &["rev-parse", "refs/aigit/main"]);
    let tree = fx
        .lab
        .git(&repo, &["rev-parse", &format!("{main_before}^{{tree}}")]);
    let db = Connection::open(data.join("state.db")).unwrap();
    let (known_ch, known_ver): (String, String) = db
        .query_row(
            "SELECT change_id, commit_sha FROM versions \
             WHERE NOT EXISTS(SELECT 1 FROM landings l WHERE l.change_id=versions.change_id AND l.version=versions.commit_sha) \
             LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    drop(db);

    let pending_ch = "88888888888888888888888888888888".to_string();
    let mk = |parents: &[&str], msg: &str| {
        let mut args = vec!["commit-tree", &tree];
        for p in parents {
            args.extend(["-p", *p]);
        }
        args.extend(["-m", msg]);
        fx.lab.git(&repo, &args)
    };
    let pending_ver = mk(
        &[&main_before],
        &format!("pending ver\n\nAigit-Change: {pending_ch}\n"),
    );
    let side_land = mk(
        &[&main_before],
        &format!("side land\n\nAigit-Change: {known_ch}\nAigit-Version: {known_ver}\n"),
    );
    let p1_pending = mk(
        &[&main_before],
        &format!("pend land\n\nAigit-Change: {pending_ch}\nAigit-Version: {pending_ver}\n"),
    );
    let merged = mk(&[&p1_pending, &side_land], "merge");
    fx.lab
        .git(&repo, &["update-ref", "refs/aigit/main", &merged]);
    Connection::open(data.join("state.db"))
        .unwrap()
        .execute("UPDATE meta SET value=?1 WHERE key='last_main'", [&merged])
        .unwrap();
    (known_ch, side_land, pending_ch, pending_ver)
}

#[test]
fn k16_and_k08_format1_upgrade_handles_side_branch_and_pending_landings() {
    let fx = Fixture::unpack("upgrade-k16-k08");
    let repo = fx.lab.repo();
    let (known_ch, side_land, pending_ch, pending_ver) = setup_format1_side_and_pending(&fx);

    // K-16: upgrade must NOT fail with `reconcile` error.
    let up = fx.lab.run(
        &repo,
        &["init", "--upgrade"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(up.code, 0, "format-1 upgrade failed: {} {}", up.out, up.err);

    // Side-branch known landing is recovered after upgrade.
    let known_view = fx
        .lab
        .request(json!({"op": "changes", "ids": [known_ch], "with": ["landings"]}));
    assert_eq!(known_view.code, 0, "{}", known_view.out);
    assert!(
        known_view.json["changes"][0]["landings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["main_commit"] == side_land.as_str()),
        "side-branch landing missing after upgrade: {}",
        known_view.out
    );

    // R-18: format-1 upgrade emits `landed` for recovered side-branch known landing
    // so a subsequent revert has a matching prior `landed` event.
    let evs = fx.lab.quiet(&repo, &["events", "--since", "0"]);
    assert!(
        evs["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "landed"
                && e["change"] == known_ch.as_str()
                && e["data"]["main"] == side_land.as_str()),
        "R-18: missing landed event for recovered side-branch landing: {evs}"
    );

    // K-08: unpublished pending landing on main before upgrade is promoted on later `publish`.
    let pub_p = fx
        .lab
        .request(json!({"op": "publish", "change": pending_ch, "commit": pending_ver}));
    assert_eq!(pub_p.code, 0, "{}", pub_p.out);
    assert_eq!(pub_p.json["landing_count"], 1, "{}", pub_p.out);
    assert_eq!(pub_p.json["latest_landed"], true, "{}", pub_p.out);
}

#[test]
fn r20_failed_validation_and_interrupted_retry_never_leave_stale_cli_meta() {
    // Subcase 1 (R-20): rejected kernel validation must not create `cli/state.db` or backup.
    let fx_fail = Fixture::unpack("upgrade-r20-valfail");
    let (repo_f, data_f) = (fx_fail.lab.repo(), fx_fail.lab.data());
    {
        let db = Connection::open(data_f.join("state.db")).unwrap();
        // Force a kernel-upgrade validation error via corrupt queue kind on an existing row.
        db.execute(
            "UPDATE queue SET kind='bogus_kind' WHERE id=(SELECT id FROM queue LIMIT 1)",
            [],
        )
        .unwrap();
    }
    let bad = fx_fail.lab.run(
        &repo_f,
        &["init", "--upgrade"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(bad.code, 1, "{} {}", bad.out, bad.err);
    assert!(
        !data_f.join("cli").join("state.db").exists(),
        "R-20: validation failure created cli/state.db"
    );
    assert!(
        !data_f.join("state.db.format1").exists(),
        "R-20: validation failure created backup"
    );

    // Subcase 2 (R-20): interrupt at `upgrade_after_cli_meta`, advance format-1 meta
    // (update `event_seen:echo`, delete `event_failed:failer`), then retry upgrade ->
    // `cli/state.db` reflects latest format-1 values with stale keys pruned.
    let fx = Fixture::unpack("upgrade-r20-retry");
    let (repo, data) = (fx.lab.repo(), fx.lab.data());
    let cut = fx.lab.run(
        &repo,
        &["init", "--upgrade"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "upgrade_after_cli_meta"),
        ],
        None,
    );
    assert_eq!(cut.code, 86);
    {
        let db = Connection::open(data.join("state.db")).unwrap();
        db.execute("UPDATE meta SET value='99' WHERE key='event_seen:echo'", [])
            .unwrap();
        db.execute("DELETE FROM meta WHERE key='event_failed:failer'", [])
            .unwrap();
    }
    let resumed = fx.lab.quiet(&repo, &["init", "--upgrade"]);
    assert_eq!(resumed["to"], 3);
    let cli = cli_db_map(&data);
    assert_eq!(cli.get("event_seen:echo").map(String::as_str), Some("99"));
    assert!(
        !cli.contains_key("event_failed:failer"),
        "R-20: stale event_failed:failer survived retry: {cli:?}"
    );
}

#[test]
fn r45_dry_run_with_nonempty_wal_and_missing_shm_creates_no_repo_shm() {
    let fx = Fixture::unpack("upgrade-r45-wal");
    let (repo, data) = (fx.lab.repo(), fx.lab.data());
    // Ensure a non-empty WAL exists and remove `-shm`.
    {
        let db = Connection::open(data.join("state.db")).unwrap();
        db.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )
        .unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA wal_autocheckpoint=0;
             UPDATE meta SET value='77' WHERE key='event_seen:echo';",
        )
        .unwrap();
    }
    let shm = data.join("state.db-shm");
    let wal = data.join("state.db-wal");
    if shm.exists() {
        std::fs::remove_file(&shm).unwrap();
    }
    assert!(
        std::fs::metadata(&wal).is_ok_and(|m| m.len() > 0),
        "expected non-empty WAL"
    );
    let before_db = std::fs::read(data.join("state.db")).unwrap();
    let before_wal = std::fs::read(&wal).unwrap();

    let dry = fx.lab.quiet(&repo, &["init", "--upgrade", "--dry-run"]);
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["to"], 3);
    assert!(
        !shm.exists(),
        "R-45: --dry-run must not create state.db-shm in .git/aigit/"
    );
    assert_eq!(std::fs::read(data.join("state.db")).unwrap(), before_db);
    assert_eq!(std::fs::read(&wal).unwrap(), before_wal);

    let upgraded = fx.lab.quiet(&repo, &["init", "--upgrade"]);
    assert_eq!(upgraded["to"], 3);
    assert_eq!(cli_db_map(&data)["event_seen:echo"], "77");
    let backup = Connection::open(data.join("state.db.format1")).unwrap();
    let saved: String = backup
        .query_row(
            "SELECT value FROM meta WHERE key='event_seen:echo'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(saved, "77");
}
