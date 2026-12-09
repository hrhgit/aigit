//! Tests for architecture review items #12, #13, #15 and `queue run`'s `brought` field.
mod common;

use common::{AIGIT, Lab, MAIN, test_path};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

fn raw_aigit(lab: &Lab, dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> (i32, String, String) {
    let mut c = Command::new(AIGIT);
    c.current_dir(dir)
        .args(args)
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("PATH", test_path([lab.root.join("bin")]))
        .env("AIGIT_NO_RUNNER", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn req_ok(lab: &Lab, req: Value) -> Value {
    let r = lab.request(req);
    assert_eq!(r.code, 0, "out={} err={}", r.out, r.err);
    r.json
}

#[test]
fn merge_and_unknown_ops_do_not_cache_in_requests() {
    let lab = Lab::new("merge-readonly");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");
    let base = lab.git(&repo, &["rev-parse", MAIN]);

    lab.set_line(&w1, "f.txt", 2, "w1-change");
    let p1 = lab.ok(&w1, &["publish"]);
    let tree1 = p1["status"]["version"]["tree"]
        .as_str()
        .unwrap()
        .to_string();
    let cid1 = p1["status"]["change"]["id"].as_str().unwrap().to_string();

    // First `merge` with a `request_id` sees current main.
    let m1 = req_ok(
        &lab,
        json!({
            "op": "merge",
            "change": cid1,
            "tree": tree1,
            "base": base,
            "request_id": "req-merge-1",
        }),
    );
    assert_eq!(m1["main"].as_str().unwrap(), base);

    // Advance main via w2 landing.
    lab.set_line(&w2, "f.txt", 9, "w2-landed");
    lab.ok(&w2, &["land", "-m", "w2"]);
    let new_main = lab.git(&repo, &["rev-parse", MAIN]);
    assert_ne!(new_main, base);

    // Replaying `merge` with the SAME `request_id` must recompute against the new main!
    let m2 = req_ok(
        &lab,
        json!({
            "op": "merge",
            "change": cid1,
            "tree": tree1,
            "base": base,
            "request_id": "req-merge-1",
        }),
    );
    assert_eq!(m2["main"].as_str().unwrap(), new_main);
    assert_ne!(m2["tree"], m1["tree"]);

    // Unknown op with `request_id` fails with `usage` without recording into `requests`.
    let r = lab.run(
        &repo,
        &["request"],
        &[],
        Some(&json!({"op": "no_such_op", "request_id": "req-unknown-1"}).to_string()),
    );
    assert_eq!(r.code, 1);
    assert_eq!(r.json["error"], "usage");

    let conn = Connection::open(lab.data().join("state.db")).unwrap();
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM requests WHERE id IN ('req-merge-1', 'req-unknown-1')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        count, 0,
        "read-only and unknown ops must not write requests"
    );
}

#[test]
fn changes_name_follows_latest_author_and_rejects_bad_labels() {
    let lab = Lab::new("name-and-labels");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // Author Alice opens change c1.
    lab.git(&w1, &["config", "user.name", "Alice"]);
    lab.set_line(&w1, "f.txt", 2, "alice-v1");
    let p1 = lab.ok(&w1, &["publish", "--title", "first title"]);
    let cid = p1["status"]["change"]["id"].as_str().unwrap().to_string();
    let v1 = p1["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let base = lab.git(&repo, &["rev-parse", MAIN]);

    // Author Bob publishes v2 of the same change (and triggers a conflict with w2).
    lab.set_line(&w2, "f.txt", 2, "w2-conflict");
    let p2 = lab.ok(&w2, &["publish"]);
    let cid2 = p2["status"]["change"]["id"].as_str().unwrap().to_string();

    lab.set_line(&w1, "f.txt", 2, "bob-v2");
    lab.git(&w1, &["add", "-A"]);
    let tree2 = lab.git(&w1, &["write-tree"]);
    let msg_v2 = format!("second title\n\nAigit-Change: {cid}\n");
    let v2 = lab.run_git_commit_tree(&repo, &tree2, &base, &msg_v2, "Bob", "bob@example.invalid");
    let pub2 = req_ok(
        &lab,
        json!({
            "op": "publish",
            "change": cid,
            "commit": v2,
            "previous": v1,
            "title": "second title",
        }),
    );
    assert_eq!(pub2["change"]["name"], "Bob");
    assert_eq!(pub2["change"]["who"]["name"], "Bob");
    assert_eq!(pub2["change"]["title"], "second title");

    // Verify `ls`, `show`, `latest`, and w2's `conflicts` all agree on "Bob".
    let ls = lab.ok(&repo, &["ls"]);
    let c_ls = ls["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == cid)
        .unwrap();
    assert_eq!(c_ls["name"], "Bob");
    assert_eq!(c_ls["who"]["name"], "Bob");

    let shown = lab.ok(&repo, &["show", &cid]);
    assert_eq!(shown["change"]["name"], "Bob");
    assert_eq!(shown["change"]["who"]["name"], "Bob");

    let latest = req_ok(&lab, json!({"op": "latest", "ids": [cid]}));
    assert_eq!(latest["changes"][0]["change"]["name"], "Bob");

    let st2 = req_ok(&lab, json!({"op": "status", "change": cid2}));
    let cf = st2["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["with"] == cid)
        .unwrap();
    assert_eq!(cf["name"], "Bob");
    assert_eq!(cf["who"]["name"], "Bob");

    // Even if an old DB row still has stale `changes.name`, reads derive from latest `who.name`.
    let conn = Connection::open(lab.data().join("state.db")).unwrap();
    conn.execute("UPDATE changes SET name='OldStale' WHERE id=?1", [&cid])
        .unwrap();
    drop(conn);
    let shown_stale = lab.ok(&repo, &["show", &cid]);
    assert_eq!(shown_stale["change"]["name"], "Bob");
    let ls_stale = lab.ok(&repo, &["ls"]);
    let c_ls_stale = ls_stale["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == cid)
        .unwrap();
    assert_eq!(c_ls_stale["name"], "Bob");

    // Invalid `Aigit-Label` trailers (missing `=` or empty key) must be rejected with `invalid`.
    for bad in ["bare_no_eq", "=value", "   =value"] {
        let msg = format!("bad label\n\nAigit-Change: {cid}\nAigit-Label: {bad}\n");
        let commit =
            lab.run_git_commit_tree(&repo, &tree2, &base, &msg, "Bob", "bob@example.invalid");
        let r = lab.run(
            &repo,
            &["request"],
            &[],
            Some(&json!({"op": "publish", "change": cid, "commit": commit}).to_string()),
        );
        assert_eq!(r.code, 1, "bad label {bad:?} must fail");
        assert_eq!(r.json["error"], "invalid", "bad label {bad:?}: {}", r.out);
    }
}

#[test]
fn cli_json_parse_errors_and_external_missing_return_json() {
    let lab = Lab::new("cli-json-errors");
    let repo = lab.repo();

    for args in [
        vec!["--json", "ls", "--bogus"],
        vec!["ls", "--bogus", "--json"],
        vec!["show", "--json"],
        vec!["--json", "queue"],
    ] {
        let (code, out, err) = raw_aigit(&lab, &repo, &args, &[]);
        assert_eq!(code, 1, "args {args:?}: out={out} err={err}");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false, "args {args:?}: {v}");
        assert_eq!(v["error"], "usage", "args {args:?}: {v}");
        assert!(v["message"].as_str().is_some_and(|m| !m.is_empty()), "{v}");
        assert!(
            err.trim().is_empty(),
            "stderr should be empty on --json: {err}"
        );
    }

    // Both `aigit --json nope` and `aigit nope --json` output structured JSON with exit code 1.
    for args in [vec!["--json", "nope"], vec!["nope", "--json"]] {
        let (code, out, err) = raw_aigit(&lab, &repo, &args, &[]);
        assert_eq!(code, 1, "args {args:?}: out={out} err={err}");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false, "args {args:?}: {v}");
        assert_eq!(v["error"], "plugin_not_found", "args {args:?}: {v}");
        assert_eq!(v["data"]["name"], "nope", "args {args:?}: {v}");
    }

    // `--help` and `--version` still succeed with code 0 even with `--json`.
    let (code, _, _) = raw_aigit(&lab, &repo, &["--json", "--help"], &[]);
    assert_eq!(code, 0);
    let (code, _, _) = raw_aigit(&lab, &repo, &["--json", "--version"], &[]);
    assert_eq!(code, 0);
}

#[test]
fn revert_hook_guard_head_error_and_unified_text() {
    let lab = Lab::new("revert-cli-cleanup");
    let repo = lab.repo();

    // `revert` without `--no-wait` under `AIGIT_LOCKS` holding this center's `queue.lock`
    // must be rejected immediately with `nested` (lock-layer guard).
    let held_env = serde_json::json!([{
        "pid": std::process::id(),
        "path": lab.data().join("queue.lock").to_string_lossy(),
    }])
    .to_string();
    let r = lab.run(
        &repo,
        &["revert", "HEAD"],
        &[("AIGIT_LOCKS", &held_env)],
        None,
    );
    assert_eq!(r.code, 1, "out={} err={}", r.out, r.err);
    assert_eq!(r.json["error"], "nested", "{}", r.json);
    let msg = r.json["message"].as_str().unwrap();
    assert!(
        msg.contains("queue.lock") && msg.contains("AIGIT_LOCKS"),
        "{}",
        r.json
    );

    // `aigit revert HEAD` on a non-landing commit must preserve `not_found`, not `invalid: HEAD`.
    let r = lab.run(&repo, &["revert", "HEAD"], &[], None);
    assert_eq!(r.code, 1);
    assert_eq!(r.json["error"], "not_found", "{}", r.json);
    assert!(
        r.json["message"].as_str().unwrap().contains("落地"),
        "{}",
        r.json
    );

    // Landing, then hook-rejected revert & rollback: check `queue ls` and `events` text.
    let w1 = lab.connect("w1");
    let before = lab.git(&repo, &["rev-parse", MAIN]);
    lab.set_line(&w1, "f.txt", 2, "landed-v1");
    lab.ok(&w1, &["land", "-m", "v1"]);
    let landed = lab.git(&repo, &["rev-parse", MAIN]);

    lab.hook("echo 'hook says nope' >&2; exit 1");
    let rev_q = lab.quiet(&repo, &["revert", "--no-wait", &landed]);
    let rb_q = lab.quiet(&repo, &["revert", "--no-wait", "--to", &before]);
    assert!(rev_q["entry"]["entry"].is_i64());
    assert!(rb_q["entry"]["entry"].is_i64());
    lab.quiet(&repo, &["queue", "run"]);

    // `queue ls --all` text distinguishes revert (`撤回落地`) and rollback (`把主干退回到`)
    // AND appends `detail.message` for both.
    let (code, qls_out, qls_err) = raw_aigit(&lab, &repo, &["queue", "ls", "--all"], &[]);
    assert_eq!(code, 0, "{qls_err}");
    assert!(qls_out.contains("撤回落地"), "{qls_out}");
    assert!(qls_out.contains("把主干退回到"), "{qls_out}");
    assert!(
        qls_out
            .lines()
            .filter(|l| l.contains("把主干退回到"))
            .all(|l| l.contains("hook says nope")),
        "rollback line must include detail.message: {qls_out}"
    );

    // `events` text for rejected revert/rollback says `撤回请求被退回`, not `落地请求被退回`.
    let (code, ev_out, ev_err) = raw_aigit(&lab, &repo, &["events", "--kind", "rejected"], &[]);
    assert_eq!(code, 0, "{ev_err}");
    assert!(ev_out.contains("撤回请求被退回"), "{ev_out}");
    assert!(!ev_out.contains("落地请求被退回"), "{ev_out}");
}

#[test]
fn queue_run_always_includes_brought_even_when_running() {
    let lab = Lab::new("queue-run-brought");
    let repo = lab.repo();
    // Hold `queue.lock` to force `queue run` to return `running: true`.
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lab.data().join("queue.lock"))
        .unwrap();
    lock.lock().unwrap();
    let r = lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(r["running"], true, "{r}");
    assert_eq!(r["brought"], json!([]), "{r}");
    drop(lock);
}

trait CommitTreeExt {
    fn run_git_commit_tree(
        &self,
        repo: &std::path::Path,
        tree: &str,
        parent: &str,
        msg: &str,
        name: &str,
        email: &str,
    ) -> String;
}

impl CommitTreeExt for Lab {
    fn run_git_commit_tree(
        &self,
        repo: &std::path::Path,
        tree: &str,
        parent: &str,
        msg: &str,
        name: &str,
        email: &str,
    ) -> String {
        let out = std::process::Command::new("git")
            .current_dir(repo)
            .args(["commit-tree", tree, "-p", parent, "-m", msg])
            .env("GIT_AUTHOR_NAME", name)
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_COMMITTER_NAME", name)
            .env("GIT_COMMITTER_EMAIL", email)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "commit-tree failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }
}

#[test]
fn publish_and_status_coalesce_head_reads_in_nolib_mode() {
    let lab = Lab::new("coalesce-head");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "open");
    lab.quiet(&w, &["publish"]);

    let count_head_reads = |args: &[&str], trace_name: &str| -> usize {
        let trace = lab.root.join(trace_name);
        let _ = fs::remove_file(&trace);
        let r = lab.run(
            &w,
            args,
            &[
                ("AIGIT_NO_LIB", "1"),
                ("AIGIT_NO_RUNNER", "1"),
                ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
            ],
            None,
        );
        assert_eq!(r.code, 0, "args={args:?} out={} err={}", r.out, r.err);
        fs::read_to_string(&trace)
            .unwrap()
            .lines()
            .filter(|l| l.contains("\"event\":\"start\"") && l.contains("HEAD^{commit}"))
            .count()
    };

    lab.set_line(&w, "f.txt", 2, "edit-path");
    let path_reads = count_head_reads(&["publish", "--path", "f.txt"], "trace-pub-path.jsonl");
    assert_eq!(
        path_reads, 1,
        "publish --path must coalesce HEAD reads into 1 git rev-parse"
    );

    let status_reads = count_head_reads(&["status", "--no-plugins"], "trace-status.jsonl");
    assert_eq!(
        status_reads, 1,
        "status must coalesce HEAD reads into 1 git rev-parse"
    );
}
