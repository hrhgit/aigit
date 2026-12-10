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

/// Minimal pure-Rust POSIX ustar extractor for the fixture archive (no external `tar`).
fn extract_tar(bytes: &[u8], dst: &Path) {
    let mut off = 0usize;
    while off + 512 <= bytes.len() {
        let hdr = &bytes[off..off + 512];
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let cstr = |slice: &[u8]| -> String {
            let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
            String::from_utf8_lossy(&slice[..end]).into_owned()
        };
        let name = cstr(&hdr[0..100]);
        let prefix = cstr(&hdr[345..500]);
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let size_s = cstr(&hdr[124..136]);
        let size = usize::from_str_radix(size_s.trim(), 8).unwrap_or(0);
        let mode_s = cstr(&hdr[100..108]);
        let mode = u32::from_str_radix(mode_s.trim(), 8).unwrap_or(0o644);
        let kind = hdr[156];
        off += 512;
        let target = dst.join(&rel);
        match kind {
            b'5' => fs::create_dir_all(&target).unwrap(),
            b'0' | 0 => {
                if let Some(p) = target.parent() {
                    fs::create_dir_all(p).unwrap();
                }
                fs::write(&target, &bytes[off..off + size]).unwrap();
                #[cfg(unix)]
                if mode & 0o111 != 0 {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&target, fs::Permissions::from_mode(mode)).unwrap();
                }
            }
            other => panic!("unexpected tar entry type {other} for {rel}"),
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
        let repo = lab.repo();
        let wt1 = lab.root.join("wt1");
        let expected = lab.root.join("expected");
        let meta: Value =
            serde_json::from_str(&fs::read_to_string(expected.join("meta.json")).unwrap()).unwrap();
        // Rewrite the two git worktree path pointer files to this temp directory
        // without touching state.db, hooks, or .git/config.
        let wt_gitdir = repo.join(".git/worktrees/wt1");
        fs::write(
            wt1.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.to_string_lossy()),
        )
        .unwrap();
        fs::write(
            wt_gitdir.join("gitdir"),
            format!("{}\n", wt1.join(".git").to_string_lossy()),
        )
        .unwrap();
        Self {
            lab,
            wt1,
            expected,
            meta,
        }
    }

    fn read_expected(&self, file: &str) -> Value {
        serde_json::from_str(&fs::read_to_string(self.expected.join(file)).unwrap()).unwrap()
    }
}

fn dir_entries(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

/// Normalize allowed format 1 -> format 2 differences on a queue entry object:
/// - `request_id` was removed in format 2;
/// - `main` (alias of `main_at`), `ended` (equals `updated` for ended entries),
///   and `checks` (empty `[]` for historical entries) were added in format 2.
fn normalize_queue_entry(mut v: Value, is_f2: bool) -> Value {
    if let Some(obj) = v.as_object_mut() {
        if is_f2 {
            assert_eq!(obj.get("main"), obj.get("main_at"), "main == main_at");
            assert_eq!(obj.get("ended"), obj.get("updated"), "ended == updated");
            assert_eq!(obj.get("checks"), Some(&json!([])), "checks == []");
            obj.remove("main");
            obj.remove("ended");
            obj.remove("checks");
        } else {
            obj.remove("request_id");
        }
    }
    v
}

/// Normalize allowed format 1 -> format 2 differences on `status --no-plugins --json`:
/// - `workdir` reflects the unpacked temp path;
/// - `parked` and `carried` were removed in format 2;
/// - `status.queue` follows the same queue-entry diff as above.
fn normalize_status(mut v: Value, root: &str, is_f2: bool) -> Value {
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
            st.insert("queue".into(), normalize_queue_entry(q, is_f2));
        }
    }
    v
}

fn normalize_show(mut v: Value, is_f2: bool) -> Value {
    if let Some(obj) = v.as_object_mut()
        && let Some(q) = obj.remove("queue")
    {
        obj.insert("queue".into(), normalize_queue_entry(q, is_f2));
    }
    v
}

fn normalize_queue_list(mut v: Value, is_f2: bool) -> Value {
    if let Some(arr) = v.get_mut("entries").and_then(Value::as_array_mut) {
        for item in arr.iter_mut() {
            let taken = std::mem::take(item);
            *item = normalize_queue_entry(taken, is_f2);
        }
    }
    v
}

fn cli_db_map(data: &Path) -> BTreeMap<String, String> {
    let db = Connection::open(data.join("cli/state.db")).unwrap();
    let mut stmt = db
        .prepare("SELECT key, value FROM state ORDER BY key")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn db_table_snapshot(db_path: &Path) -> BTreeMap<String, Vec<Vec<String>>> {
    let db = Connection::open(db_path).unwrap();
    let mut tstmt = db
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap();
    let tables: Vec<String> = tstmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut out = BTreeMap::new();
    for t in tables {
        let mut s = db.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
        let cols = s.column_count();
        let mut rows: Vec<Vec<String>> = s
            .query_map([], |r| {
                let mut row = Vec::with_capacity(cols);
                for i in 0..cols {
                    let val: rusqlite::types::Value = r.get(i)?;
                    row.push(format!("{val:?}"));
                }
                Ok(row)
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        rows.sort();
        out.insert(t, rows);
    }
    out
}

#[test]
fn dry_run_leaves_files_byte_identical_and_plain_init_refuses_format_1() {
    let fx = Fixture::unpack("upgrade-dry-run");
    let repo = fx.lab.repo();
    let data = fx.lab.data();
    let db_path = data.join("state.db");
    let post_hook = repo.join(".git/hooks/post-commit");
    let moved_hook = repo.join(".git/hooks/reference-transaction");
    let config_path = repo.join(".git/config");

    let db_before = fs::read(&db_path).unwrap();
    let post_before = fs::read(&post_hook).unwrap();
    let moved_before = fs::read(&moved_hook).unwrap();
    let cfg_before = fs::read(&config_path).unwrap();
    let files_before = dir_entries(&data);

    // Plain `aigit init` and `aigit status` both refuse format 1 and point to the one upgrade command.
    for args in [&["init"][..], &["status", "--no-plugins"][..]] {
        let r = fx.lab.run(&repo, args, &[("AIGIT_NO_RUNNER", "1")], None);
        assert_ne!(r.code, 0, "{args:?} must refuse format 1");
        assert_eq!(r.json["error"], "format");
        let msg = r.json["message"].as_str().unwrap();
        assert!(msg.contains("aigit init --upgrade"), "{msg}");
        assert!(msg.contains("--dry-run"), "{msg}");
    }

    // `--dry-run` inspects everything without modifying any file or creating backups/locks/cli db.
    let dry = fx.lab.quiet(&repo, &["init", "--upgrade", "--dry-run"]);
    assert_eq!(dry["from"], 1);
    assert_eq!(dry["to"], 2);
    assert_eq!(dry["dry_run"], true);
    assert_eq!(
        dry["backup"].as_str().unwrap(),
        data.join("state.db.format1").to_string_lossy()
    );
    let steps = dry["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 6);
    for s in steps {
        assert_eq!(s["done"], false, "{s}");
        assert!(!s["name"].as_str().unwrap_or("").is_empty(), "{s}");
        assert!(!s["detail"].as_str().unwrap_or("").is_empty(), "{s}");
    }
    let removed = common::strings(&dry["removed_configs"]);
    assert!(
        removed.contains(&"aigit.landHere".to_string()),
        "{removed:?}"
    );
    assert!(
        removed.contains(&"aigit.landingsFrom".to_string()),
        "{removed:?}"
    );

    assert_eq!(fs::read(&db_path).unwrap(), db_before, "state.db changed");
    assert_eq!(
        fs::read(&post_hook).unwrap(),
        post_before,
        "post-commit changed"
    );
    assert_eq!(
        fs::read(&moved_hook).unwrap(),
        moved_before,
        "reference-transaction changed"
    );
    assert_eq!(
        fs::read(&config_path).unwrap(),
        cfg_before,
        "config changed"
    );
    assert_eq!(dir_entries(&data), files_before, "data dir entries changed");
}

#[test]
fn upgrade_preserves_outputs_continues_work_events_cursor_and_is_rerunnable() {
    let fx = Fixture::unpack("upgrade-full");
    let repo = fx.lab.repo();
    let data = fx.lab.data();
    let old_root = fx.meta["tmp_root"].as_str().unwrap();
    let new_root = fx.lab.root.to_string_lossy().into_owned();
    let last_seq = fx.meta["last_event_seq"].as_i64().unwrap();

    // Perform upgrade.
    let up = fx.lab.quiet(&repo, &["init", "--upgrade"]);
    assert_eq!(up["from"], 1);
    assert_eq!(up["to"], 2);
    assert_eq!(up["dry_run"], false);
    assert_eq!(up["unmapped"], json!([]));
    let backup = PathBuf::from(up["backup"].as_str().unwrap());
    assert!(backup.is_file(), "backup state.db.format1 missing");
    // Backup is a standalone valid format-1 SQLite DB.
    let bdb = Connection::open(&backup).unwrap();
    let bfmt: String = bdb
        .query_row("SELECT value FROM meta WHERE key='format'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(bfmt, "1");
    drop(bdb);

    // Kernel DB has format 2, exact 12 tables, and only kernel meta keys.
    let kdb = Connection::open(data.join("state.db")).unwrap();
    let ktables: Vec<String> = kdb
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(ktables.len(), 12, "{ktables:?}");
    let kmeta: BTreeMap<String, String> = kdb
        .prepare("SELECT key, value FROM meta ORDER BY key")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(kmeta.get("format").map(String::as_str), Some("2"));
    for k in kmeta.keys() {
        assert!(
            matches!(
                k.as_str(),
                "format" | "machine" | "last_main" | "merge_rules" | "events_durable"
            ),
            "unexpected kernel meta key {k}"
        );
    }
    drop(kdb);

    // CLI DB has migrated marks and did NOT import retired spread_gen/spread_owed.
    let cli = cli_db_map(&data);
    assert!(cli.contains_key("branch_seen:main"), "{cli:?}");
    assert!(cli.contains_key("branch_note"), "{cli:?}");
    assert!(cli.contains_key("spread_seen"), "{cli:?}");
    assert_eq!(
        cli.get("event_seen:echo").map(String::as_str),
        Some(fx.meta["event_seen_echo"].as_str().unwrap())
    );
    assert!(
        cli.get("event_failed:failer")
            .is_some_and(|v| v.contains("simulated plugin failure")),
        "{cli:?}"
    );
    assert!(!cli.contains_key("spread_gen"));
    assert!(!cli.contains_key("spread_owed"));

    // Old reference-transaction hook removed; retired configs unset.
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

    // Compare status, ls, show, queue ls --all, events, and git first-parent log against pre-upgrade snapshots.
    assert_eq!(
        normalize_status(
            fx.lab.quiet(&repo, &["status", "--no-plugins"]),
            &new_root,
            true
        ),
        normalize_status(fx.read_expected("status_repo.json"), old_root, false)
    );
    assert_eq!(
        normalize_status(
            fx.lab.quiet(&fx.wt1, &["status", "--no-plugins"]),
            &new_root,
            true
        ),
        normalize_status(fx.read_expected("status_wt1.json"), old_root, false)
    );
    assert_eq!(
        fx.lab.quiet(&repo, &["ls"]),
        fx.read_expected("ls_open.json")
    );
    assert_eq!(
        fx.lab.quiet(&repo, &["ls", "--all"]),
        fx.read_expected("ls_all.json")
    );
    for (key, file) in [
        ("c1", "show_landed.json"),
        ("c2", "show_reverted.json"),
        ("c_hook", "show_hook_rejected.json"),
        ("c_conflict", "show_conflict_rejected.json"),
        ("c_open", "show_open.json"),
    ] {
        let id = fx.meta[key].as_str().unwrap();
        assert_eq!(
            normalize_show(fx.lab.quiet(&repo, &["show", id]), true),
            normalize_show(fx.read_expected(file), false),
            "show mismatch for {key}"
        );
    }
    assert_eq!(
        normalize_queue_list(fx.lab.quiet(&repo, &["queue", "ls", "--all"]), true),
        normalize_queue_list(fx.read_expected("queue_ls_all.json"), false)
    );
    assert_eq!(
        fx.lab.quiet(&repo, &["events", "--since", "0"]),
        fx.read_expected("events.json")
    );
    let log_after = fx.lab.git(
        &repo,
        &["log", "--first-parent", "--format=%H %s", "refs/aigit/main"],
    );
    let log_before = fs::read_to_string(fx.expected.join("git_log_main.txt")).unwrap();
    assert_eq!(log_after.trim(), log_before.trim());

    // Continue working after upgrade: publish, land, and revert a pre-upgrade landing.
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

    // Event sequence strictly continues from pre-upgrade max; plugin cursor did not reset.
    let new_events = fx
        .lab
        .quiet(&repo, &["events", "--since", &last_seq.to_string()]);
    let arr = new_events["events"].as_array().unwrap();
    assert!(!arr.is_empty());
    assert_eq!(arr[0]["seq"].as_i64().unwrap(), last_seq + 1);
    let _ = fx
        .lab
        .run(&repo, &["plugin", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
    let seen_lines = fs::read_to_string(&delivered_log).unwrap();
    let delivered_seqs: Vec<i64> = seen_lines
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).unwrap()["seq"].as_i64())
        .collect();
    assert!(!delivered_seqs.is_empty());
    assert_eq!(delivered_seqs[0], last_seq + 1);
    assert!(
        delivered_seqs.iter().all(|&s| s > last_seq),
        "plugin replayed old events: {delivered_seqs:?} (last_seq={last_seq})"
    );

    // Re-running `--upgrade` on format 2 is idempotent and does not overwrite backup.
    let backup_bytes = fs::read(&backup).unwrap();
    let rerun_dry = fx.lab.quiet(&repo, &["init", "--upgrade", "--dry-run"]);
    assert_eq!(rerun_dry["from"], 2);
    assert_eq!(rerun_dry["to"], 2);
    assert_eq!(rerun_dry["dry_run"], true);
    let rerun_text = fx.lab.text(&repo, &["init", "--upgrade"]);
    assert!(rerun_text.contains("已经是格式 2"), "{rerun_text}");
    assert_eq!(fs::read(&backup).unwrap(), backup_bytes);
}

#[test]
fn upgrade_refuses_active_queue_held_lock_and_main_mismatch_without_committing() {
    // 1. Active queue entry refused (neither --dry-run nor real cancels it).
    let fx1 = Fixture::unpack("upgrade-active-queue");
    let db_path = fx1.lab.data().join("state.db");
    {
        let db = Connection::open(&db_path).unwrap();
        db.execute(
            "INSERT INTO queue(change_id, version, message, state, reason, detail, attempts, enqueued, updated, kind)
             VALUES('c', 'v', 'pending', 'waiting', 'hook', '{}', 1, 100, 100, 'land')",
            [],
        )
        .unwrap();
    }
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
                .contains("先用旧版程序把队列排空或取消（aigit queue ls）"),
            "{}",
            r.json
        );
    }
    let db = Connection::open(&db_path).unwrap();
    let still_waiting: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM queue WHERE state='waiting'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let still_f1: String = db
        .query_row("SELECT value FROM meta WHERE key='format'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(still_waiting, 1);
    assert_eq!(still_f1, "1");
    drop(db);

    // 2. Held center lock refused with holder explanation.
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

    // 3. Reconcile mismatch rolls back entire kernel transaction (DB stays format 1).
    let fx3 = Fixture::unpack("upgrade-reconcile-fail");
    let db3 = fx3.lab.data().join("state.db");
    {
        let db = Connection::open(&db3).unwrap();
        db.execute(
            "DELETE FROM landings WHERE main_commit=?1",
            [fx3.meta["landing1"].as_str().unwrap()],
        )
        .unwrap();
    }
    let bad = fx3.lab.run(
        &fx3.lab.repo(),
        &["init", "--upgrade"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_ne!(bad.code, 0);
    assert_eq!(bad.json["error"], "reconcile");
    let db = Connection::open(&db3).unwrap();
    let fmt: String = db
        .query_row("SELECT value FROM meta WHERE key='format'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(fmt, "1", "failed reconcile must leave DB at format 1");
    let has_origins: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='origins')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        has_origins,
        "rolled-back tx must keep format 1 tables intact"
    );
}

#[test]
fn upgrade_handles_user_and_chained_reference_transaction_hooks_and_unmapped_reason() {
    // 1. User's own reference-transaction hook stays untouched; retired main_moved reason preserved & reported.
    let fx1 = Fixture::unpack("upgrade-user-hook");
    let hook_path = fx1.lab.repo().join(".git/hooks/reference-transaction");
    let custom = "#!/bin/sh\necho user-custom-ref-tx\n";
    write_exec(&hook_path, custom);
    {
        let db = Connection::open(fx1.lab.data().join("state.db")).unwrap();
        db.execute(
            "INSERT INTO queue(change_id, version, message, state, reason, detail, attempts, enqueued, updated, kind)
             VALUES('c_mm', 'v_mm', 'retry cap', 'rejected', 'main_moved', '{\"infra\":true,\"message\":\"moved\"}', 20, 100, 120, 'land')",
            [],
        )
        .unwrap();
    }
    let up = fx1.lab.quiet(&fx1.lab.repo(), &["init", "--upgrade"]);
    assert_eq!(fs::read_to_string(&hook_path).unwrap(), custom);
    let hook_step = up["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "hooks_and_init")
        .unwrap();
    assert!(hook_step["detail"].as_str().unwrap().contains("保留不动"));
    let unmapped = up["unmapped"].as_array().unwrap();
    assert_eq!(unmapped.len(), 1, "{unmapped:?}");
    assert_eq!(unmapped[0]["reason"], "main_moved");
    let q = fx1.lab.quiet(&fx1.lab.repo(), &["queue", "ls", "--all"]);
    assert!(
        q["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["reason"] == "main_moved"),
        "main_moved history entry must not be silently dropped"
    );

    // 2. Old chained reference-transaction hook restores user's original hook.
    let fx2 = Fixture::unpack("upgrade-chained-hook");
    let hooks_dir = fx2.lab.repo().join(".git/hooks");
    let orig_body = "#!/bin/sh\necho restored-orig\n";
    write_exec(
        &hooks_dir.join("reference-transaction.aigit-orig"),
        orig_body,
    );
    let chained_wrapper = "#!/bin/sh\n# aigit-moved-hook\nrc=0\ninput=$(cat)\ncase \"$0\" in\n  */*) hook_dir=\"${0%/*}\" ;;\n  *) hook_dir=\".\" ;;\nesac\norig=\"$hook_dir/\"'reference-transaction.aigit-orig'\nif [ -x \"$orig\" ]; then\n  printf '%s\\n' \"$input\" | \"$orig\" \"$@\"\n  rc=$?\nfi\nprintf '%s\\n' \"$input\" | aigit main-hook --moved || true\nexit \"$rc\"\n";
    write_exec(&hooks_dir.join("reference-transaction"), chained_wrapper);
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
    let ref_db = db_table_snapshot(&reference.lab.data().join("state.db"));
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
        let repo = fx.lab.repo();
        let data = fx.lab.data();
        let cut = fx.lab.run(
            &repo,
            &["init", "--upgrade"],
            &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", fp)],
            None,
        );
        assert_eq!(cut.code, 86, "failpoint {fp} must exit 86");
        assert!(
            data.join("state.db.format1").is_file(),
            "{fp}: backup missing"
        );
        let mid_fmt: String = Connection::open(data.join("state.db"))
            .unwrap()
            .query_row("SELECT value FROM meta WHERE key='format'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(
            mid_fmt == "2",
            expect_f2_mid,
            "{fp}: unexpected mid-crash format {mid_fmt}"
        );
        if fp == "upgrade_after_cli_meta" {
            assert!(cli_db_map(&data).contains_key("branch_seen:main"));
        }
        if fp == "upgrade_after_db" {
            assert!(repo.join(".git/hooks/reference-transaction").is_file());
        }

        // Resume by re-running `aigit init --upgrade`.
        let resumed = fx.lab.quiet(&repo, &["init", "--upgrade"]);
        assert_eq!(resumed["to"], 2);
        assert!(!repo.join(".git/hooks/reference-transaction").exists());
        assert_eq!(
            fx.lab
                .git_code(&repo, &["config", "--local", "--get", "aigit.landHere"])
                .0,
            1
        );
        assert_eq!(
            db_table_snapshot(&data.join("state.db")),
            ref_db,
            "{fp}: final kernel DB differs from one-shot upgrade"
        );
        assert_eq!(
            cli_db_map(&data),
            ref_cli,
            "{fp}: final cli/state.db differs from one-shot upgrade"
        );
        assert_eq!(fx.lab.quiet(&repo, &["ls", "--all"]), ref_ls);
        assert_eq!(fx.lab.quiet(&repo, &["queue", "ls", "--all"]), ref_q);
        assert_eq!(fx.lab.quiet(&repo, &["events", "--since", "0"]), ref_ev);
    }
}
