//! Unified change-id prefix resolution across kernel ops and `aigit revert`
//! single-pass disambiguation (W17.1, W17.2).
mod common;

use common::Lab;
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn git_stdin(lab: &Lab, dir: &Path, args: &[&str], stdin: &str) -> String {
    let mut child = Command::new("git")
        .current_dir(dir)
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

/// Publish a synthetic version commit for an explicit 32-hex `change` ID on
/// current `aigit/main`, modifying a single file `path` to `content`.
fn publish_id(lab: &Lab, change: &str, path: &str, content: &str) -> String {
    let repo = lab.repo();
    let main = lab.main();
    let blob = git_stdin(lab, &repo, &["hash-object", "-w", "--stdin"], content);
    let mut entries = lab.git(&repo, &["ls-tree", &main]);
    let mut lines: Vec<String> = entries
        .lines()
        .filter(|l| !l.ends_with(&format!("\t{path}")))
        .map(str::to_string)
        .collect();
    lines.push(format!("100644 blob {blob}\t{path}"));
    entries = lines.join("\n") + "\n";
    let tree = git_stdin(lab, &repo, &["mktree"], &entries);
    let msg = format!("change {path}\n\nAigit-Change: {change}\n");
    let commit = lab.git(&repo, &["commit-tree", &tree, "-p", &main, "-m", &msg]);
    let r = lab.request(json!({"op": "publish", "change": change, "commit": commit}));
    assert_eq!(r.code, 0, "publish {change}: {}", r.out);
    commit
}

fn assert_ambiguous(r: &common::Run, label: &str, expected: &[&str]) {
    assert_ne!(r.code, 0, "{label} should fail: {}", r.out);
    assert_eq!(r.json["error"], "usage", "{label}: {}", r.out);
    let msg = r.json["message"].as_str().unwrap_or("");
    for id in expected {
        assert!(
            msg.contains(id),
            "{label} message must list candidate {id}: {msg}"
        );
    }
    let cands: Vec<&str> = r.json["data"]["candidates"]
        .as_array()
        .expect("data.candidates array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(cands, expected, "{label}: {}", r.out);
}

fn change_ops_for(id: &str, v2: &str, v2_tree: &str, main: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("show", json!({"op": "show", "id": id})),
        ("status", json!({"op": "status", "change": id})),
        ("events", json!({"op": "events", "since": 0, "change": id})),
        (
            "merge",
            json!({"op": "merge", "change": id, "tree": v2_tree, "base": main}),
        ),
        ("close", json!({"op": "close", "change": id})),
        (
            "enqueue",
            json!({"op": "enqueue", "change": id, "version": v2}),
        ),
        ("revert", json!({"op": "revert", "change": id})),
    ]
}

#[test]
fn all_change_ops_resolve_unique_prefix_report_not_found_and_usage_with_candidates() {
    let mut lab = Lab::new("prefix-resolve");
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    let c1 = "aa110000000000000000000000000001";
    let c2 = "aa220000000000000000000000000002";
    let v1 = publish_id(&lab, c1, "p1.txt", "one\n");
    let v2 = publish_id(&lab, c2, "p2.txt", "two\n");
    let main = lab.main();
    let v2_tree = lab.git(&lab.repo(), &["rev-parse", &format!("{v2}^{{tree}}")]);

    // Land c1 so `revert` by change prefix has an active landing to target.
    let enq1 = lab.request(json!({"op": "enqueue", "change": &c1[..6], "version": v1}));
    assert_eq!(enq1.code, 0, "enqueue by unique prefix: {}", enq1.out);
    assert_eq!(enq1.json["change"], c1, "{}", enq1.out);
    lab.quiet(&lab.repo(), &["queue", "run"]);

    // 1. Unique prefix works across every change-taking kernel op + CLI `events --change`.
    let show = lab.request(json!({"op": "show", "id": &c2[..6]}));
    assert_eq!(show.code, 0, "show: {}", show.out);
    assert_eq!(show.json["change"]["id"], c2);
    let status = lab.request(json!({"op": "status", "change": &c2[..6]}));
    assert_eq!(status.code, 0, "status: {}", status.out);
    assert_eq!(status.json["change"]["id"], c2);
    let ev_req = lab.request(json!({"op": "events", "since": 0, "change": &c2[..8]}));
    assert_eq!(ev_req.code, 0, "events op: {}", ev_req.out);
    assert!(
        ev_req.json["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["change"] == c2),
        "events --change with 8-char prefix must match: {}",
        ev_req.out
    );
    let ev_cli = lab.ok(
        &lab.repo(),
        &["events", "--since", "0", "--change", &c2[..8]],
    );
    assert!(
        ev_cli["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["change"] == c2),
        "CLI events --change with 8-char prefix must match: {ev_cli}"
    );
    let merged = lab.request(json!({
        "op": "merge", "change": &c2[..6], "tree": v2_tree, "base": main,
    }));
    assert_eq!(merged.code, 0, "merge: {}", merged.out);
    let rev = lab.request(json!({"op": "revert", "change": &c1[..6]}));
    assert_eq!(rev.code, 0, "revert by prefix: {}", rev.out);
    assert_eq!(rev.json["change"], c1, "{}", rev.out);

    // 2. Nonexistent hex prefix returns `not_found` across all change-taking ops.
    for (name, req) in change_ops_for("deadbeef", &v2, &v2_tree, &main) {
        let r = lab.request(req);
        assert_ne!(r.code, 0, "{name} missing should fail: {}", r.out);
        assert_eq!(r.json["error"], "not_found", "{name}: {}", r.out);
    }

    // 3. Ambiguous prefix returns `usage` with candidate list across all ops (including `latest`).
    let expected = [c1, c2];
    for (name, req) in change_ops_for("aa", &v2, &v2_tree, &main) {
        assert_ambiguous(&lab.request(req), name, &expected);
    }
    let lat = lab.request(json!({"op": "latest", "ids": ["aa"]}));
    assert_eq!(lat.code, 0, "latest: {}", lat.out);
    let item = &lat.json["changes"][0];
    assert_eq!(item["ok"], false, "{item}");
    assert_eq!(item["error"], "usage", "{item}");
    assert!(
        item["message"].as_str().unwrap_or("").contains(c1)
            && item["message"].as_str().unwrap_or("").contains(c2),
        "latest ambiguous item must list candidates: {item}"
    );

    // 4. `close` by unique prefix closes the resolved change.
    let closed = lab.request(json!({"op": "close", "change": &c2[..6]}));
    assert_eq!(closed.code, 0, "close by prefix: {}", closed.out);
    assert_eq!(closed.json["change"]["id"], c2);
    assert_eq!(closed.json["change"]["state"], "closed");
}

#[test]
fn revert_cli_resolves_once_and_rejects_landing_change_ambiguity() {
    let mut lab = Lab::new("revert-ambiguous");
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));

    // Land c1 to obtain a real landing commit SHA on main.
    let c1 = "11111111111111111111111111111111";
    let v1 = publish_id(&lab, c1, "a.txt", "alpha\n");
    let e1 = lab.request(json!({"op": "enqueue", "change": c1, "version": v1}));
    assert_eq!(e1.code, 0, "{}", e1.out);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let landing1 = lab.main();

    // Create and land c2 whose change ID shares the first 8 hex chars with `landing1`.
    let prefix = &landing1[..8];
    let c2 = format!("{prefix}222222222222222222222222");
    let v2 = publish_id(&lab, &c2, "b.txt", "beta\n");
    let e2 = lab.request(json!({"op": "enqueue", "change": c2, "version": v2}));
    assert_eq!(e2.code, 0, "{}", e2.out);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let landing2 = lab.main();
    assert_ne!(landing1, landing2);

    // Ambiguous 8-char prefix matches BOTH landing1 and change c2: must fail with `usage`.
    let amb = lab.run(&lab.repo(), &["revert", "--no-wait", prefix], &[], None);
    assert_ne!(amb.code, 0, "ambiguous revert must fail: {}", amb.out);
    assert_eq!(amb.json["error"], "usage", "{}", amb.out);
    let msg = amb.json["message"].as_str().unwrap_or("");
    assert!(
        msg.contains(&landing1[..8]) && msg.contains(&c2),
        "message must mention both landing and change: {msg}"
    );
    // Nothing was queued.
    let q = lab.ok(&lab.repo(), &["queue", "ls"]);
    assert_eq!(q["entries"].as_array().unwrap().len(), 0, "{q}");

    // Writing the full 40-char landing SHA unambiguously reverts landing1.
    let r_land = lab.ok(&lab.repo(), &["revert", "--no-wait", &landing1]);
    assert_eq!(r_land["entry"]["kind"], "revert", "{r_land}");
    assert_eq!(r_land["entry"]["reverts"], landing1.as_str(), "{r_land}");

    // Writing the full 32-char change ID unambiguously reverts c2's landing (landing2).
    let r_chg = lab.ok(&lab.repo(), &["revert", "--no-wait", &c2]);
    assert_eq!(r_chg["entry"]["kind"], "revert", "{r_chg}");
    assert_eq!(r_chg["entry"]["reverts"], landing2.as_str(), "{r_chg}");

    // A non-landing git commit (the initial commit before any landings) still reports `not_found`.
    let init_commit = lab.git(&lab.repo(), &["rev-list", "--max-parents=0", "aigit/main"]);
    let non_land = lab.run(
        &lab.repo(),
        &["revert", "--no-wait", &init_commit],
        &[],
        None,
    );
    assert_ne!(non_land.code, 0, "{}", non_land.out);
    assert_eq!(non_land.json["error"], "not_found", "{}", non_land.out);
}
