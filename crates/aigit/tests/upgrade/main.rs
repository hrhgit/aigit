//! End-to-end tests for format 1/2 -> format 3 center upgrade (`aigit init --upgrade`).
//!
//! Deletion condition: delete this test (together with
//! `crates/aigit-core/src/store/upgrade/`, `crates/aigit/src/upgrade/`,
//! and `crates/aigit/tests/fixtures/format1/`) once `/srv/aigit` has switched
//! to format 3 and one stable release has been cut afterward.
mod cases;
#[path = "../common/mod.rs"]
mod common;
mod format2;
mod format2_review;

use common::Lab;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const FIXTURE_TAR: &[u8] = include_bytes!("../fixtures/format1/center.tar");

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

pub(crate) struct Fixture {
    pub(crate) lab: Lab,
    pub(crate) wt1: PathBuf,
    pub(crate) expected: PathBuf,
    pub(crate) meta: Value,
}

impl Fixture {
    pub(crate) fn unpack(name: &str) -> Self {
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

    pub(crate) fn expected(&self, file: &str) -> Value {
        serde_json::from_str(&fs::read_to_string(self.expected.join(file)).unwrap()).unwrap()
    }
}

/// The first ordinary CLI command after upgrade closes the fixture's detached
/// reopened change. Compare all other events against the original snapshot.
fn before_revert_cleanup(fx: &Fixture, mut events: Value) -> Value {
    let close = events["events"].as_array_mut().unwrap().pop().unwrap();
    assert_eq!(close["kind"], "closed");
    assert_eq!(close["change"], fx.meta["c2"]);
    assert_eq!(close["data"]["reason"], "reverted");
    assert!(close["time"].is_i64());
    assert_eq!(close["seq"], events["next"]);
    events["next"] = json!(close["seq"].as_i64().unwrap() - 1);
    events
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
/// - `reverted` (`[]`) added in format 2 (verified explicitly before stripping);
/// - `status.queue` follows `norm_entry`.
fn norm_status(mut v: Value, root: &str, is_f2: bool) -> Value {
    strip_merge_rules(&mut v);
    if let Some(obj) = v.as_object_mut() {
        if let Some(wd) = obj.get("workdir").and_then(Value::as_str) {
            obj.insert("workdir".into(), json!(wd.replace(root, "<ROOT>")));
        }
        if is_f2 {
            assert_eq!(obj.remove("catch_up_blocked"), Some(json!([])));
            assert_eq!(obj.remove("catch_up_blocked_conflict"), Some(json!(false)));
            assert_eq!(
                obj.remove("catch_up_blocked_uncommitted"),
                Some(json!(false))
            );
            assert_eq!(obj.remove("caught_up_steps"), Some(json!([])));
            assert_eq!(obj.remove("caught_up_step_list"), Some(json!([])));
            assert!(obj.remove("missed_landing").is_some());
            assert_eq!(obj.remove("reverted_skipped"), Some(json!(0)));
            assert_eq!(obj.remove("reverted_superseded"), Some(json!(0)));
            assert_eq!(obj.remove("unfinished_write"), Some(json!(false)));
            assert_eq!(obj.remove("unfinished_write_detail"), Some(Value::Null));
            assert_eq!(
                obj.remove("unpublished"),
                Some(json!({"commits": 0, "files": 0}))
            );
            assert_eq!(
                obj.remove("reverted_total").and_then(|v| v.as_u64()),
                obj["reverted"].as_array().map(|rows| rows.len() as u64)
            );
            assert!(
                obj.remove("reverted").is_some_and(|r| r.is_array()),
                "format 2 status must include `reverted` array"
            );
        } else {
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

/// Allowed format 1 -> format 3 `ls --json` diff: `close_reason` added in uxcli
/// (verified `null` on open changes and non-empty string on closed changes before stripping).
fn norm_ls(mut v: Value) -> Value {
    if let Some(arr) = v.get_mut("changes").and_then(Value::as_array_mut) {
        for item in arr.iter_mut() {
            let Some(obj) = item.as_object_mut() else {
                continue;
            };
            let is_open = obj.get("state").and_then(Value::as_str) == Some("open");
            let reason = obj.remove("close_reason");
            if is_open {
                assert_eq!(
                    reason,
                    Some(Value::Null),
                    "open change close_reason: {obj:?}"
                );
            } else {
                assert!(
                    reason
                        .as_ref()
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty()),
                    "closed change close_reason: {obj:?}"
                );
            }
        }
    }
    v
}

/// Allowed format 1 -> format 2 `show --json` diffs:
/// - `queue` follows `norm_entry`;
/// - `dir.attached` was added in format 2 (`kreq2`) and is verified explicitly before stripping.
fn norm_show(mut v: Value, is_f2: bool, expect_attached: bool) -> Value {
    strip_merge_rules(&mut v);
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

/// The merge-rules fingerprint changed algorithm in 3c61bb397 (only the portable part counts),
/// so the format 1 snapshots hold old values: check each is still a 16-hex string and drop it.
/// The fingerprint itself is tested in `kernel_merge_rules`.
fn strip_merge_rules(v: &mut Value) {
    match v {
        Value::Object(obj) => {
            if let Some(fp) = obj.remove("merge_rules") {
                let fp = fp.as_str().unwrap_or_default();
                assert!(
                    fp.len() == 16 && fp.chars().all(|c| c.is_ascii_hexdigit()),
                    "merge_rules: {fp:?}"
                );
            }
            obj.values_mut().for_each(strip_merge_rules);
        }
        Value::Array(rows) => rows.iter_mut().for_each(strip_merge_rules),
        _ => {}
    }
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

pub(crate) fn cli_db_map(data: &Path) -> BTreeMap<String, String> {
    let db = Connection::open(data.join("cli/state.db")).unwrap();
    db.prepare("SELECT key, value FROM state ORDER BY key")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

pub(crate) fn db_snapshot(db_path: &Path) -> BTreeMap<String, Vec<Vec<String>>> {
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
        (&json!(1), &json!(3), &json!(true))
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
        (&json!(1), &json!(3), &json!(false), &json!([]))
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
    assert_eq!(kmeta.get("format").map(String::as_str), Some("3"));
    assert!(kmeta.keys().all(|k| matches!(
        k.as_str(),
        "format"
            | "machine"
            | "last_main"
            | "trunk_main"
            | "trunk_step"
            | "merge_rules"
            | "events_durable"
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
        (&json!(3), &json!(3), &json!(true))
    );
    assert!(
        fx.lab
            .text(&repo, &["init", "--upgrade"])
            .contains("已经是格式 3")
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
    let mut expected_open = fx.expected("ls_open.json");
    expected_open["changes"]
        .as_array_mut()
        .unwrap()
        .retain(|c| c["id"] != fx.meta["c2"]);
    assert_eq!(norm_ls(fx.lab.quiet(&repo, &["ls"])), expected_open);
    let mut expected_all = fx.expected("ls_all.json");
    let reopened = expected_all["changes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|c| c["id"] == fx.meta["c2"])
        .unwrap();
    reopened["state"] = json!("closed");
    assert_eq!(norm_ls(fx.lab.quiet(&repo, &["ls", "--all"])), expected_all);
    for (key, file, attached) in [
        ("c1", "show_landed.json", false),
        ("c2", "show_reverted.json", false),
        ("c_hook", "show_hook_rejected.json", false),
        ("c_conflict", "show_conflict_rejected.json", false),
        ("c_open", "show_open.json", true),
    ] {
        let id = fx.meta[key].as_str().unwrap();
        let actual = norm_show(fx.lab.quiet(&repo, &["show", id]), true, attached);
        let mut expected = norm_show(fx.expected(file), false, attached);
        if key == "c2" {
            expected["change"]["state"] = json!("closed");
            expected["change"]["close_reason"] = json!("reverted");
            assert!(actual["change"]["closed"].is_i64());
            expected["change"]["closed"] = actual["change"]["closed"].clone();
        }
        assert_eq!(actual, expected, "{key}");
    }
    assert_eq!(
        norm_queue(fx.lab.quiet(&repo, &["queue", "ls", "--all"]), true),
        norm_queue(fx.expected("queue_ls_all.json"), false)
    );
    assert_eq!(
        before_revert_cleanup(&fx, fx.lab.quiet(&repo, &["events", "--since", "0"])),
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
