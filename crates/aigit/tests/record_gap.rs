//! CLI record observations and backfill, with no host plugins installed.

use crate::common::{Lab, aigit_bin};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

fn gitdir(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"]))
}

fn status(lab: &Lab, dir: &Path) -> Value {
    lab.quiet(dir, &["status", "--no-plugins"])
}

fn config(lab: &Lab, seconds: &str) {
    lab.git(&lab.repo(), &["config", "aigit.recordAfter", seconds]);
}

fn queue(lab: &Lab) {
    lab.quiet(&lab.repo(), &["queue", "run"]);
}

fn age(lab: &Lab, seconds: i64) {
    let db = rusqlite::Connection::open(lab.data().join("cli/state.db")).unwrap();
    db.execute(
        "UPDATE record_dir SET checked=checked-?1,since=since-?1",
        [seconds],
    )
    .unwrap();
}

#[test]
fn backfill_keeps_bytes_and_never_enters_the_landing_queue() {
    let lab = Lab::new("record-bytes");
    let work = lab.connect("script");
    let main = lab.main();
    let bytes = b"\x00\x83\xff\n\r\x00";
    fs::write(work.join("result.bin"), bytes).unwrap();
    assert_eq!(
        status(&lab, &work)["record"]["files"],
        json!(["result.bin"])
    );
    config(&lab, "1");
    age(&lab, 2);
    queue(&lab);
    assert!(status(&lab, &work)["status"].is_null());
    let pending = status(&lab, &lab.repo());
    assert_eq!(pending["record_dirs"][0]["state"], "gap", "{pending}");
    // A hold blocks automatic follow, but permits recording.
    lab.quiet(&work, &["hold", "script"]);
    age(&lab, 2);
    let out = lab.run(
        &lab.repo(),
        &["queue", "run"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_AGENT", "codex/inherited")],
        None,
    );
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    let saved = status(&lab, &work);
    assert_eq!(saved["record"]["state"], "clean", "{saved}");
    let version = &saved["status"]["version"];
    assert_eq!(version["labels"]["recorded-by"], "backfill", "{saved}");
    assert!(version["who"]["agent"].is_null(), "{version}");
    let oid = version["commit"].as_str().unwrap();
    let blob = lab
        .command("git", &work)
        .args(["show", &format!("{oid}:result.bin")])
        .output()
        .unwrap();
    assert!(blob.status.success());
    assert_eq!(blob.stdout, bytes);
    assert_eq!(fs::read(work.join("result.bin")).unwrap(), bytes);
    assert_eq!(lab.main(), main);
    assert_eq!(lab.git(&work, &["rev-parse", "HEAD"]), main);
    assert_eq!(
        lab.quiet(&lab.repo(), &["queue", "ls", "--all"])["entries"],
        json!([])
    );
    lab.write(&work, "later", "normal\n");
    let normal = lab.run(
        &work,
        &["publish"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_AGENT", "codex/normal")],
        None,
    );
    assert_eq!(normal.code, 0, "{} {}", normal.out, normal.err);
    let version = &normal.json["status"]["version"];
    assert_eq!(version["who"]["agent"], "codex/normal");
    assert!(version["labels"].get("recorded-by").is_none(), "{version}");
}

#[test]
fn normal_versions_restart_the_wait_and_concurrent_runners_backfill_once() {
    let lab = Lab::new("record-concurrent");
    let work = lab.connect("work");
    config(&lab, "1");
    lab.write(&work, "v", "initial\n");
    lab.quiet(&work, &["publish"]);
    lab.write(
        &work, "gap", "unseen
",
    );
    age(&lab, 2);
    queue(&lab);
    for expected in 2..=4 {
        lab.write(&work, "v", &format!("{expected}\n"));
        lab.quiet(&work, &["publish", "--path", "v"]);
        age(&lab, 2);
        queue(&lab);
        let view = status(&lab, &work);
        assert_eq!(view["status"]["versions"], expected, "{view}");
        assert_eq!(view["record"]["state"], "gap", "{view}");
    }
    age(&lab, 2);
    let spawn = || {
        lab.command(aigit_bin(), &lab.repo())
            .env("AIGIT_NO_RUNNER", "1")
            .args(["queue", "run"])
            .spawn()
            .unwrap()
    };
    let (mut one, mut two) = (spawn(), spawn());
    assert!(one.wait().unwrap().success() && two.wait().unwrap().success());
    let view = status(&lab, &work);
    assert_eq!(view["status"]["versions"], 5, "{view}");
    assert_eq!(view["record"]["state"], "clean", "{view}");
}

#[test]
fn due_record_check_does_not_replace_a_live_follow_wait() {
    let lab = Lab::new("record-keep-wait");
    let writer = lab.connect("writer");
    let busy = lab.connect("busy");
    let lock = File::options()
        .write(true)
        .open(gitdir(&lab, &busy).join("aigit-work.lock"))
        .unwrap();
    lock.lock().unwrap();
    lab.write(&writer, "new", "new");
    lab.quiet(&writer, &["land", "--no-wait"]);
    queue(&lab);
    let db = rusqlite::Connection::open(lab.data().join("cli/state.db")).unwrap();
    let wait_id = || -> String {
        db.query_row(
            "SELECT wait_id FROM follow_dir WHERE reason='busy'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let original = wait_id();
    age(&lab, 601);
    let run = lab.run(&lab.repo(), &["queue", "run", "--background"], &[], None);
    assert_eq!(run.code, 0, "{} {}", run.out, run.err);
    assert_eq!(
        wait_id(),
        original,
        "checking for unrecorded files restarted follow"
    );
    assert_eq!(
        status(&lab, &writer)["record_dirs"][0]["reason"],
        "command_busy"
    );
    // Match LockGuard: another test can fork just before close, briefly
    // keeping the lock alive during the only command that can request follow.
    lock.unlock().unwrap();
    drop(lock);
    lab.ok(&lab.repo(), &["ls"]);
    lab.wait_followed(&busy, &lab.main());
    assert_eq!(lab.read(&busy, "new"), "new");
}

#[test]
fn occupied_writer_does_not_stop_other_directories_and_removed_rows_are_pruned() {
    let lab = Lab::new("record-busy");
    let (busy, ready) = (lab.connect("busy"), lab.connect("ready"));
    config(&lab, "1");
    for dir in [&busy, &ready] {
        lab.write(dir, "dirty", "dirty\n");
    }
    age(&lab, 2);
    queue(&lab);
    age(&lab, 2);
    let lock = File::options()
        .write(true)
        .open(gitdir(&lab, &busy).join("aigit-work.lock"))
        .unwrap();
    lock.lock().unwrap();
    queue(&lab);
    let other = status(&lab, &ready);
    assert_eq!(other["record"]["state"], "clean", "{other}");
    assert_eq!(other["record_dirs"][0]["reason"], "command_busy", "{other}");
    lock.unlock().unwrap();
    drop(lock);
    assert_eq!(status(&lab, &busy)["record"]["state"], "gap");
    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", busy.to_str().unwrap()],
    );
    age(&lab, 2);
    queue(&lab);
    assert_eq!(status(&lab, &ready)["record_dirs"], json!([]));
}

#[test]
fn unsettled_directories_are_unknown_and_left_in_place() {
    let lab = Lab::new("record-unsettled");
    lab.no_follow();
    let cases = [
        (lab.connect("writing"), "unfinished_write"),
        (lab.connect("merging"), "merging"),
        (lab.connect("conflict"), "unresolved"),
        (lab.connect("git-op"), "git_busy"),
        (lab.connect("bad-index"), "sample_failed"),
    ];
    let main = lab.main();
    let mut preserved = Vec::new();
    for (dir, code) in &cases {
        let gd = gitdir(&lab, dir);
        lab.write(dir, "dirty", "mine\n");
        let (path, bytes) = match *code {
            "unfinished_write" => (gd.join("aigit-apply.json"), b"broken write".to_vec()),
            "merging" => (
                gd.join("aigit-work.json"),
                serde_json::to_vec(&json!({"merging":{"head":main,"main":main}})).unwrap(),
            ),
            "unresolved" => (
                gd.join("aigit-work.json"),
                serde_json::to_vec(&json!({"unresolved":["dirty"]})).unwrap(),
            ),
            "git_busy" => (gd.join("CHERRY_PICK_HEAD"), main.as_bytes().to_vec()),
            "sample_failed" => (gd.join("aigit-index"), b"invalid index".to_vec()),
            _ => unreachable!(),
        };
        fs::write(&path, &bytes).unwrap();
        preserved.push((path, bytes));
        let view = status(&lab, dir);
        assert_eq!(view["record"]["state"], "unknown", "{view}");
        assert_eq!(view["record"]["reason"], *code, "{view}");
    }
    config(&lab, "0");
    queue(&lab);
    queue(&lab);
    let view = status(&lab, &lab.repo());
    assert_eq!(
        view["record_dirs"].as_array().unwrap().len(),
        cases.len(),
        "{view}"
    );
    for (path, bytes) in preserved {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    assert_eq!(lab.quiet(&lab.repo(), &["ls"])["changes"], json!([]));
}

#[test]
fn kick_runs_due_checks_and_idle_run_skips_sampling() {
    let lab = Lab::new("record-kick");
    lab.no_follow();
    let work = lab.connect("script");
    config(&lab, "600");
    queue(&lab);
    let trace = lab.root.join("idle-git.jsonl");
    let idle = lab.run(
        &lab.repo(),
        &["queue", "run"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
        ],
        None,
    );
    assert_eq!(idle.code, 0, "{} {}", idle.out, idle.err);
    for line in fs::read_to_string(trace).unwrap_or_default().lines() {
        let event: Value = serde_json::from_str(line).unwrap();
        if let Some(args) = event["argv"].as_array() {
            assert!(
                !args
                    .iter()
                    .any(|arg| arg == "ls-files" || arg == "diff-index")
            );
        }
    }
    lab.write(&work, "gap", "unrecorded\n");
    age(&lab, 601);
    lab.ok(&lab.repo(), &["ls"]);
    lab.wait_until("background record check", || {
        status(&lab, &lab.repo())["record_dirs"][0]["state"] == "gap"
    });
    age(&lab, 601);
    lab.ok(&lab.repo(), &["ls"]);
    lab.wait_until("background record backfill", || {
        status(&lab, &lab.repo())["record_dirs"] == json!([])
    });
    assert_eq!(status(&lab, &work)["record"]["state"], "clean");
}

#[test]
fn return_to_baseline_is_recorded_within_an_open_change() {
    let lab = Lab::new("record-baseline");
    lab.no_follow();
    let work = lab.connect("script");
    lab.write(&work, "added", "recorded\n");
    lab.quiet(&work, &["publish"]);
    let change = lab.change(&work);
    lab.quiet(&work, &["hold", "script"]);
    fs::remove_file(work.join("added")).unwrap();
    assert_eq!(status(&lab, &work)["record"]["files"], json!(["added"]));
    config(&lab, "0");
    queue(&lab);
    queue(&lab);
    let view = status(&lab, &work);
    assert_eq!(view["record"]["state"], "clean", "{view}");
    let saved = lab.request(json!({"op": "changes", "ids": [change], "with": ["versions"]}));
    let versions = saved.json["changes"][0]["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2, "{}", saved.out);
    assert_eq!(
        versions[1]["labels"]["recorded-by"], "backfill",
        "{}",
        saved.out
    );
}

#[test]
fn ignored_files_are_omitted_and_gitlinks_are_detected() {
    let lab = Lab::new("record-unsupported");
    let work = lab.connect("script");
    fs::write(gitdir(&lab, &work).join("ignore"), b"ignored\n").unwrap();
    lab.git(
        &work,
        &[
            "config",
            "core.excludesFile",
            gitdir(&lab, &work).join("ignore").to_str().unwrap(),
        ],
    );
    lab.write(&work, "ignored", "leave out\n");
    assert_eq!(status(&lab, &work)["record"]["state"], "clean");
    let nested = work.join("embedded");
    fs::create_dir(&nested).unwrap();
    lab.git(&nested, &["init", "-q"]);
    lab.git(&nested, &["commit", "--allow-empty", "-qm", "nested"]);
    assert_eq!(status(&lab, &work)["record"]["reason"], "unsupported_path");
}

// macOS 无法在本地文件系统上创建这个文件名。原始字节到状态的转换在
// workdir::record_check 的单元测试中跨平台验证。
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn non_utf8_paths_are_reported() {
    use std::os::unix::ffi::OsStrExt;
    let lab = Lab::new("record-non-utf8");
    let work = lab.connect("script");
    fs::write(work.join(std::ffi::OsStr::from_bytes(b"bad-\xff")), "data").unwrap();
    assert_eq!(status(&lab, &work)["record"]["reason"], "unsupported_path");
}
