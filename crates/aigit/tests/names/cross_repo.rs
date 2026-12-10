//! Cross-repo name propagation (#149) and optional `who` on revert/rollback.

use crate::common::{self, Lab, MAIN, landed};
use crate::trailer;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn setup_center_and_clones(lab: &Lab) -> (PathBuf, PathBuf, PathBuf) {
    let root = lab.root.clone();
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();
    lab.git(&src, &["init", "-q", "-b", "main"]);
    lab.write(&src, "f.txt", common::LINES);
    lab.git(&src, &["add", "-A"]);
    lab.git(&src, &["commit", "-q", "-m", "init"]);

    let center = root.join("center.git");
    lab.git(
        &root,
        &[
            "clone",
            "-q",
            "--bare",
            src.to_str().unwrap(),
            center.to_str().unwrap(),
        ],
    );
    lab.quiet(&center, &["init"]);
    lab.quiet(&center, &["queue", "run"]);

    let c = root.join("c");
    lab.git(
        &root,
        &["clone", "-q", center.to_str().unwrap(), c.to_str().unwrap()],
    );
    lab.quiet(&c, &["init"]);
    lab.quiet(&c, &["queue", "run"]);

    let b = root.join("b");
    lab.git(
        &root,
        &["clone", "-q", center.to_str().unwrap(), b.to_str().unwrap()],
    );
    lab.quiet(&b, &["init"]);
    lab.quiet(&b, &["queue", "run"]);
    (center, b, c)
}

fn publish_and_land_bob_on_center(
    lab: &Lab,
    center: &Path,
    b: &Path,
) -> (String, String, String, String) {
    lab.git(b, &["config", "user.name", "bob"]);
    lab.git(b, &["config", "user.email", "bob@example.com"]);
    lab.git(b, &["config", "aigit.machineName", "workstation"]);
    lab.set_line(b, "f.txt", 2, "from bob");
    let pub_b = lab.run(
        b,
        &["publish"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_AGENT", "codex/ab12cd34")],
        None,
    );
    assert_eq!(pub_b.code, 0, "{} {}", pub_b.out, pub_b.err);
    let change = pub_b.json["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version = pub_b.json["published"].as_str().unwrap().to_string();
    let b_machine_id = lab.ok(b, &["show", &change])["dir"]["machine"]
        .as_str()
        .unwrap()
        .to_string();

    lab.git(
        b,
        &[
            "push",
            "-q",
            center.to_str().unwrap(),
            &format!("{version}:refs/aigit/v/{change}/{version}"),
        ],
    );
    let ask_center = |mut req: Value| {
        if let Some(m) = req.as_object_mut() {
            m.entry("protocol").or_insert_with(|| json!(2));
        }
        lab.run(
            center,
            &["request"],
            &[("AIGIT_NO_RUNNER", "1")],
            Some(&req.to_string()),
        )
    };
    assert_eq!(
        ask_center(json!({"op": "publish", "change": change, "commit": version})).code,
        0
    );
    assert_eq!(
        ask_center(json!({"op": "enqueue", "change": change, "version": version})).code,
        0
    );
    lab.quiet(center, &["queue", "run"]);

    let landed_commit = lab.git(center, &["rev-parse", MAIN]);
    let land_msg = lab.git(center, &["log", "-1", "--format=%B", &landed_commit]);
    assert_eq!(
        trailer(&land_msg, "Aigit-Machine").as_deref(),
        Some(format!("{b_machine_id} workstation").as_str()),
        "{land_msg}"
    );
    assert_eq!(
        trailer(&land_msg, "Aigit-Agent").as_deref(),
        Some("codex/ab12cd34"),
        "{land_msg}"
    );
    (change, version, b_machine_id, landed_commit)
}

// 149. 落地提交照抄它落的那一版的 Aigit-Machine、Aigit-Agent；
// 从别的仓库推过来的版本落地、再把主干拉回去，名字都在；撤回提交写发起撤回的那一方的。
#[test]
fn acceptance_149_landing_copies_trailers_across_repos_and_revert_uses_initiator() {
    let lab = Lab::empty("names-149");
    let (center, b, c) = setup_center_and_clones(&lab);
    let (change, version, b_machine_id, landed_commit) =
        publish_and_land_bob_on_center(&lab, &center, &b);

    for peer in [&b, &c] {
        lab.git(
            peer,
            &[
                "fetch",
                "-q",
                center.to_str().unwrap(),
                &format!("{MAIN}:{MAIN}"),
            ],
        );
    }

    let expected_who = json!({
        "name": "bob",
        "email": "bob@example.com",
        "machine": "workstation",
        "machine_id": b_machine_id,
        "agent": "codex/ab12cd34",
    });
    let shown_b = lab.ok(&b, &["show", &change]);
    assert_eq!(shown_b["landed"][0]["who"], expected_who, "{shown_b}");

    // Clone C reads main before it has the version: cached as pending and promoted on publish.
    let c_landed = || {
        let events = lab.ok(&c, &["events", "--limit", "1000"])["events"].clone();
        events
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "landed" && e["change"] == change)
            .cloned()
    };
    lab.quiet(&c, &["status"]);
    assert!(c_landed().is_none(), "a version C does not have");
    let fetch = format!("refs/aigit/v/{change}/{version}:refs/aigit/v/{change}/{version}");
    lab.git(&c, &["fetch", "-q", center.to_str().unwrap(), &fetch]);
    let published = lab.run(
        &c,
        &["request"],
        &[("AIGIT_NO_RUNNER", "1")],
        Some(
            &json!({"protocol": 2, "op": "publish", "change": change, "commit": version})
                .to_string(),
        ),
    );
    assert_eq!(published.code, 0, "{}", published.out);
    let promoted = c_landed().expect("publish promotes pending landing");
    assert_eq!(promoted["data"]["who"], expected_who, "{promoted}");
    assert_eq!(promoted["data"]["main"], landed_commit.as_str());

    // Revert on center writes the reverter's Aigit-Machine and Aigit-Agent.
    lab.git(&center, &["config", "user.name", "carol"]);
    lab.git(&center, &["config", "user.email", "carol@example.com"]);
    lab.git(&center, &["config", "aigit.machineName", "reviewer-box"]);
    let rev = lab.run(
        &center,
        &["revert", &landed_commit],
        &[("AIGIT_AGENT", "agy/99887766")],
        None,
    );
    assert_eq!(rev.code, 0, "{} {}", rev.out, rev.err);
    lab.settle_at(&center, &center.join("aigit"));
    let rev_msg = lab.git(&center, &["log", "-1", "--format=%B", MAIN]);
    let rev_machine = trailer(&rev_msg, "Aigit-Machine").expect("revert has Aigit-Machine");
    assert!(rev_machine.ends_with(" reviewer-box"), "{rev_msg}");
    assert_eq!(
        trailer(&rev_msg, "Aigit-Agent").as_deref(),
        Some("agy/99887766"),
        "{rev_msg}"
    );
}

// revert 和 revert --to 请求支持可选 who（远端发起方身份），省略时回退到中心本机身份；非法 who 显式拒绝。
#[test]
fn revert_and_rollback_requests_honor_optional_who() {
    let lab = Lab::new("revert-who");
    let repo = lab.repo();
    lab.git(&repo, &["config", "user.name", "server-bot"]);
    lab.git(&repo, &["config", "user.email", "bot@center.invalid"]);
    lab.git(&repo, &["config", "aigit.machineName", "center-box"]);

    let start = lab.main();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    let l1 = lab.ok(&w1, &["land"]);
    assert!(landed(&l1), "{l1}");
    lab.settle();
    let landing1 = lab.main();

    let remote_who = json!({
        "name": "remote-alice",
        "email": "alice@remote.invalid",
        "machine": "remote-laptop",
        "machine_id": "11112222333344445555666677778888",
        "agent": "claude/deadbeef",
    });

    // Invalid who is rejected cleanly.
    let bad_type = lab.request(json!({"op": "enqueue", "revert": landing1, "who": "nope"}));
    assert_eq!(
        (bad_type.code, bad_type.json["error"].as_str()),
        (1, Some("usage"))
    );
    let bad_agent = lab.request(json!({
        "op": "enqueue", "revert": landing1, "who": {"name": "a", "agent": "missing-slash"}
    }));
    assert_eq!(
        (bad_agent.code, bad_agent.json["error"].as_str()),
        (1, Some("bad_name"))
    );
    for half in [
        json!({"name": "a", "email": "a@b", "machine": "laptop"}),
        json!({"name": "a", "email": "a@b", "machine_id": "1111222233334444"}),
    ] {
        let bad = lab.request(json!({"op": "enqueue", "revert": landing1, "who": half}));
        assert_eq!(
            (bad.code, bad.json["error"].as_str()),
            (1, Some("bad_name"))
        );
    }

    // Single revert and rollback (`--to`) with remote `who`.
    let r1 = lab.request(json!({"op": "enqueue", "revert": landing1, "who": remote_who}));
    assert_eq!(r1.code, 0, "{}", r1.out);
    assert_eq!(lab.ok(&repo, &["queue", "run"])["running"], false);
    let rev1 = lab.main();
    assert_eq!(
        lab.git(&repo, &["log", "-1", "--format=%an <%ae>", &rev1]),
        "remote-alice <alice@remote.invalid>"
    );
    let rev1_msg = lab.git(&repo, &["log", "-1", "--format=%B", &rev1]);
    assert_eq!(
        trailer(&rev1_msg, "Aigit-Machine").as_deref(),
        Some("11112222333344445555666677778888 remote-laptop"),
        "{rev1_msg}"
    );
    assert_eq!(
        trailer(&rev1_msg, "Aigit-Agent").as_deref(),
        Some("claude/deadbeef"),
        "{rev1_msg}"
    );

    let r2 = lab.request(json!({
        "op": "enqueue", "to": start, "expect": {"main": rev1}, "who": remote_who
    }));
    assert_eq!(r2.code, 0, "{}", r2.out);
    assert_eq!(lab.ok(&repo, &["queue", "run"])["running"], false);
    let rev2 = lab.main();
    assert_eq!(
        lab.git(&repo, &["log", "-1", "--format=%an <%ae>", &rev2]),
        "remote-alice <alice@remote.invalid>"
    );
    let rev2_msg = lab.git(&repo, &["log", "-1", "--format=%B", &rev2]);
    assert_eq!(
        trailer(&rev2_msg, "Aigit-Machine").as_deref(),
        Some("11112222333344445555666677778888 remote-laptop"),
        "{rev2_msg}"
    );
    assert_eq!(
        trailer(&rev2_msg, "Aigit-Agent").as_deref(),
        Some("claude/deadbeef"),
        "{rev2_msg}"
    );
}
