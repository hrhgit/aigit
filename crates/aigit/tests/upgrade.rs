//! End-to-end tests for format 1 -> format 2 center upgrade (`aigit init --upgrade`).
//!
//! Deletion condition: delete this test (together with
//! `crates/aigit-core/src/store/upgrade.rs`, `crates/aigit/src/upgrade.rs`,
//! and `crates/aigit/tests/fixtures/format1/`) once `/srv/aigit` has switched
//! to format 2 and one stable release has been cut afterward.
mod common;

use common::{Lab, write_exec};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

const FIXTURE_TAR: &[u8] = include_bytes!("fixtures/format1/center.tar");

fn extract_tar(bytes: &[u8], dst: &Path) {
    let mut off = 0usize;
    while off + 512 <= bytes.len() {
        let hdr = &bytes[off..off + 512];
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let cstr = |s: &[u8]| {
            String::from_utf8_lossy(&s[..s.iter().position(|&b| b == 0).unwrap_or(s.len())])
                .into_owned()
        };
        let (name, prefix) = (cstr(&hdr[0..100]), cstr(&hdr[345..500]));
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let size = usize::from_str_radix(cstr(&hdr[124..136]).trim(), 8).unwrap_or(0);
        let mode = u32::from_str_radix(cstr(&hdr[100..108]).trim(), 8).unwrap_or(0o644);
        off += 512;
        let target = dst.join(&rel);
        match hdr[156] {
            b'5' => fs::create_dir_all(&target).unwrap(),
            b'0' | 0 => {
                fs::create_dir_all(target.parent().unwrap()).unwrap();
                fs::write(&target, &bytes[off..off + size]).unwrap();
                #[cfg(unix)]
                if mode & 0o111 != 0 {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&target, fs::Permissions::from_mode(mode)).unwrap();
                }
            }
            other => panic!("unexpected tar type {other} for {rel}"),
        }
        off += size.div_ceil(512) * 512;
    }
}

struct Fixture {
    lab: Lab,
    wt1: PathBuf,
    expected: PathBuf,
    meta: Value,
}

impl Fixture {
    fn unpack(name: &str) -> Self {
        let lab = Lab::empty(name);
        extract_tar(FIXTURE_TAR, &lab.root);
        let (repo, wt1, expected) = (lab.repo(), lab.root.join("wt1"), lab.root.join("expected"));
        let meta: Value =
            serde_json::from_str(&fs::read_to_string(expected.join("meta.json")).unwrap()).unwrap();
        let wt_gitdir = repo.join(".git/worktrees/wt1");
        fs::write(
            wt1.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .unwrap();
        fs::write(
            wt_gitdir.join("gitdir"),
            format!("{}\n", wt1.join(".git").display()),
        )
        .unwrap();
        Self {
            lab,
            wt1,
            expected,
            meta,
        }
    }

    fn expected(&self, file: &str) -> Value {
        serde_json::from_str(&fs::read_to_string(self.expected.join(file)).unwrap()).unwrap()
    }
}

fn dir_entries(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

/// Allowed format 1 -> format 2 queue-entry JSON diffs:
/// - `request_id` removed in format 2;
/// - `main` (== `main_at`), `ended` (== `updated`), and `checks` (`[]`) added in format 2.
fn norm_entry(mut v: Value, is_f2: bool) -> Value {
    if let Some(obj) = v.as_object_mut() {
        if is_f2 {
            assert_eq!(obj.get("main"), obj.get("main_at"));
            assert_eq!(obj.get("ended"), obj.get("updated"));
            assert_eq!(obj.get("checks"), Some(&json!([])));
            for k in ["main", "ended", "checks"] {
                obj.remove(k);
            }
        } else {
            obj.remove("request_id");
        }
    }
    v
}

/// Allowed format 1 -> format 2 `status --no-plugins --json` diffs:
/// - `workdir` path normalized to `<ROOT>`;
/// - deprecated `parked` and `carried` removed in format 2;
/// - `status.queue` follows `norm_entry`.
fn norm_status(mut v: Value, root: &str, is_f2: bool) -> Value {
    if let Some(obj) = v.as_object_mut() {
        if let Some(wd) = obj.get("workdir").and_then(Value::as_str) {
            obj.insert("workdir".into(), json!(wd.replace(root, "<ROOT>")));
        }
        if !is_f2 {
            obj.remove("parked");
            obj.remove("carried");
        }
        if let Some(st) = obj.get_mut("status").and_then(Value::as_object_mut)
            && let Some(q) = st.remove("queue")
        {
            st.insert("queue".into(), norm_entry(q, is_f2));
        }
    }
    v
}

/// Allowed format 1 -> format 2 `show --json` diffs:
/// - `queue` follows `norm_entry`;
/// - `dir.attached` was added in format 2 (`kreq2`) and is verified explicitly before stripping.
fn norm_show(mut v: Value, is_f2: bool, expect_attached: bool) -> Value {
    if let Some(obj) = v.as_object_mut() {
        if let Some(q) = obj.remove("queue") {
            obj.insert("queue".into(), norm_entry(q, is_f2));
        }
        if is_f2 && let Some(dir) = obj.get_mut("dir").and_then(Value::as_object_mut) {
            assert_eq!(dir.remove("attached"), Some(json!(expect_attached)));
        }
    }
    v
}

fn norm_queue(mut v: Value, is_f2: bool) -> Value {
    if let Some(arr) = v.get_mut("entries").and_then(Value::as_array_mut) {
        for item in arr.iter_mut() {
            let taken = std::mem::take(item);
            *item = norm_entry(taken, is_f2);
        }
    }
    v
}

fn cli_db_map(data: &Path) -> BTreeMap<String, String> {
    let db = Connection::open(data.join("cli/state.db")).unwrap();
    db.prepare("SELECT key, value FROM state ORDER BY key")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn db_snapshot(db_path: &Path) -> BTreeMap<String, Vec<Vec<String>>> {
    let db = Connection::open(db_path).unwrap();
    let tables: Vec<String> = db
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    tables
        .into_iter()
        .map(|t| {
            let mut s = db.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
            let cols = s.column_count();
            let mut rows: Vec<Vec<String>> = s
                .query_map([], |r| {
                    Ok((0..cols)
                        .map(|i| format!("{:?}", r.get::<_, rusqlite::types::Value>(i).unwrap()))
                        .collect())
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            rows.sort();
            (t, rows)
        })
        .collect()
}

#[test]
fn dry_run_leaves_files_byte_identical_and_plain_init_refuses_format_1() {
    let fx = Fixture::unpack("upgrade-dry-run");
    let (repo, data) = (fx.lab.repo(), fx.lab.data());
    let paths = [
        data.join("state.db"),
        repo.join(".git/hooks/post-commit"),
        repo.join(".git/hooks/reference-transaction"),
        repo.join(".git/config"),
    ];
    let before: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
    let entries_before = dir_entries(&data);

    for args in [&["init"][..], &["status", "--no-plugins"][..]] {
        let r = fx.lab.run(&repo, args, &[("AIGIT_NO_RUNNER", "1")], None);
        assert_ne!(r.code, 0);
        assert_eq!(r.json["error"], "format");
        let msg = r.json["message"].as_str().unwrap();
        assert!(
            msg.contains("aigit init --upgrade") && msg.contains("--dry-run"),
            "{msg}"
        );
    }

    let dry = fx.lab.quiet(&repo, &["init", "--upgrade", "--dry-run"]);
    assert_eq!(
        (&dry["from"], &dry["to"], &dry["dry_run"]),
        (&json!(1), &json!(2), &json!(true))
    );
    assert_eq!(
        dry["backup"].as_str().unwrap(),
        data.join("state.db.format1").to_string_lossy()
    );
    let steps = dry["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 6);
    assert!(
        steps
            .iter()
            .all(|s| s["done"] == false && !s["name"].as_str().unwrap_or("").is_empty())
    );
    let removed = common::strings(&dry["removed_configs"]);
    assert!(
        removed.contains(&"aigit.landHere".into())
            && removed.contains(&"aigit.landingsFrom".into())
    );

    for (p, exp) in paths.iter().zip(&before) {
        assert_eq!(
            &fs::read(p).unwrap(),
            exp,
            "{} changed on --dry-run",
            p.display()
        );
    }
    assert_eq!(dir_entries(&data), entries_before);
}

#[test]
fn upgrade_migrates_schema_cli_marks_hooks_configs_and_reruns() {
    let fx = Fixture::unpack("upgrade-schema");
    let (repo, data) = (fx.lab.repo(), fx.lab.data());

    let up = fx.lab.quiet(&repo, &["init", "--upgrade"]);
    assert_eq!(
        (&up["from"], &up["to"], &up["dry_run"], &up["unmapped"]),
        (&json!(1), &json!(2), &json!(false), &json!([]))
    );
    let backup = PathBuf::from(up["backup"].as_str().unwrap());
    let bfmt: String = Connection::open(&backup)
        .unwrap()
        .query_row("SELECT value FROM meta WHERE key='format'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(bfmt, "1");

    let snap = db_snapshot(&data.join("state.db"));
    assert_eq!(snap.len(), 12);
    let kdb = Connection::open(data.join("state.db")).unwrap();
    let has_versions_head: bool = kdb
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='versions_head')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        has_versions_head,
        "upgraded DB must include versions_head index"
    );
    let kmeta: BTreeMap<String, String> = kdb
        .prepare("SELECT key, value FROM meta")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(kmeta.get("format").map(String::as_str), Some("2"));
    assert!(kmeta.keys().all(|k| matches!(
        k.as_str(),
        "format" | "machine" | "last_main" | "merge_rules" | "events_durable"
    )));

    let cli = cli_db_map(&data);
    assert!(
        cli.contains_key("branch_seen:main")
            && cli.contains_key("branch_note")
            && cli.contains_key("spread_seen")
    );
    assert_eq!(
        cli.get("event_seen:echo").map(String::as_str),
        fx.meta["event_seen_echo"].as_str()
    );
    assert!(
        cli.get("event_failed:failer")
            .is_some_and(|v| v.contains("simulated plugin failure"))
    );
    assert!(!cli.contains_key("spread_gen") && !cli.contains_key("spread_owed"));

    assert!(!repo.join(".git/hooks/reference-transaction").exists());
    assert_eq!(
        fx.lab
            .git_code(&repo, &["config", "--local", "--get", "aigit.landHere"])
            .0,
        1
    );
    assert_eq!(
        fx.lab
            .git_code(&repo, &["config", "--local", "--get", "aigit.landingsFrom"])
            .0,
        1
    );

    let backup_bytes = fs::read(&backup).unwrap();
    let rerun_dry = fx.lab.quiet(&repo, &["init", "--upgrade", "--dry-run"]);
    assert_eq!(
        (&rerun_dry["from"], &rerun_dry["to"], &rerun_dry["dry_run"]),
        (&json!(2), &json!(2), &json!(true))
    );
    assert!(
        fx.lab
            .text(&repo, &["init", "--upgrade"])
            .contains("已经是格式 2")
    );
    assert_eq!(fs::read(&backup).unwrap(), backup_bytes);
}

#[test]
fn upgrade_outputs_match_format_1_snapshots() {
    let fx = Fixture::unpack("upgrade-outputs");
    let repo = fx.lab.repo();
    let old_root = fx.meta["tmp_root"].as_str().unwrap();
    let new_root = fx.lab.root.to_string_lossy().into_owned();
    fx.lab.quiet(&repo, &["init", "--upgrade"]);

    assert_eq!(
        norm_status(
            fx.lab.quiet(&repo, &["status", "--no-plugins"]),
            &new_root,
            true
        ),
        norm_status(fx.expected("status_repo.json"), old_root, false)
    );
    assert_eq!(
        norm_status(
            fx.lab.quiet(&fx.wt1, &["status", "--no-plugins"]),
            &new_root,
            true
        ),
        norm_status(fx.expected("status_wt1.json"), old_root, false)
    );
    assert_eq!(fx.lab.quiet(&repo, &["ls"]), fx.expected("ls_open.json"));
    assert_eq!(
        fx.lab.quiet(&repo, &["ls", "--all"]),
        fx.expected("ls_all.json")
    );
    for (key, file, attached) in [
        ("c1", "show_landed.json", false),
        ("c2", "show_reverted.json", false),
        ("c_hook", "show_hook_rejected.json", false),
        ("c_conflict", "show_conflict_rejected.json", false),
        ("c_open", "show_open.json", true),
    ] {
        let id = fx.meta[key].as_str().unwrap();
        assert_eq!(
            norm_show(fx.lab.quiet(&repo, &["show", id]), true, attached),
            norm_show(fx.expected(file), false, attached),
            "{key}"
        );
    }
    assert_eq!(
        norm_queue(fx.lab.quiet(&repo, &["queue", "ls", "--all"]), true),
        norm_queue(fx.expected("queue_ls_all.json"), false)
    );
    assert_eq!(
        fx.lab.quiet(&repo, &["events", "--since", "0"]),
        fx.expected("events.json")
    );
    let log_after = fx.lab.git(
        &repo,
        &["log", "--first-parent", "--format=%H %s", "refs/aigit/main"],
    );
    assert_eq!(
        log_after.trim(),
        fs::read_to_string(fx.expected.join("git_log_main.txt"))
            .unwrap()
            .trim()
    );
}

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

    // Format 3 refused without touching DB; uninitialized repo refused cleanly.
    let fx3 = Fixture::unpack("upgrade-bad-format");
    Connection::open(fx3.lab.data().join("state.db"))
        .unwrap()
        .execute("UPDATE meta SET value='3' WHERE key='format'", [])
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
        assert_eq!(mid_fmt == "2", expect_f2_mid, "{fp}");

        let resumed = fx.lab.quiet(&repo, &["init", "--upgrade"]);
        assert_eq!(resumed["to"], 2);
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
        assert_eq!(fx.lab.quiet(&repo, &["events", "--since", "0"]), ref_ev);
    }
}
