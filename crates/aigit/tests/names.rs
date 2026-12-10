//! Three-part names (owner, machine, agent): docs/core/names.md,
//! docs/core/acceptance.md #148-#151.
mod common;

use common::{Lab, MAIN, landed};
use serde_json::{Value, json};
use std::fs;

fn trailer(msg: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}: ");
    let lines: Vec<&str> = msg.trim_end().lines().collect();
    let start = lines
        .iter()
        .rposition(|l| l.trim().is_empty())
        .map_or(0, |b| b + 1);
    lines[start..]
        .iter()
        .filter_map(|l| l.strip_prefix(&prefix))
        .map(|v| v.trim().to_string())
        .next_back()
}

// 148. 记版本时设了 AIGIT_AGENT 和 aigit.machineName：版本提交带 Aigit-Machine、
// Aigit-Agent，show、ls、status 冲突、事件和给 hook 的输入里 who 三段齐全；
// 都没设时机器名是主机名，agent 是 null。
#[test]
fn acceptance_148_three_part_names_and_defaults() {
    let lab = Lab::new("names-148");
    let repo = lab.repo();
    lab.git(&repo, &["config", "user.name", "alice"]);
    lab.git(&repo, &["config", "user.email", "alice@example.com"]);
    lab.git(&repo, &["config", "aigit.machineName", "my laptop"]);

    let hook_in = lab.root.join("hook-in.json");
    lab.hook(&format!("cat > '{}'", hook_in.display()));

    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // w1 publishes with configured machine name (containing a space) and AIGIT_AGENT.
    lab.set_line(&w1, "f.txt", 1, "alice edit");
    let p1 = lab.run(
        &w1,
        &["publish"],
        &[("AIGIT_AGENT", "claude/5f3a9999")],
        None,
    );
    assert_eq!(p1.code, 0, "{} {}", p1.out, p1.err);
    let c1 = p1.json["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let v1 = p1.json["published"].as_str().unwrap().to_string();

    let v1_msg = lab.git(&repo, &["log", "-1", "--format=%B", &v1]);
    let shown1 = lab.ok(&repo, &["show", &c1]);
    let machine_id = shown1["dir"]["machine"].as_str().unwrap().to_string();
    assert_eq!(
        trailer(&v1_msg, "Aigit-Machine").as_deref(),
        Some(format!("{machine_id} my laptop").as_str()),
        "{v1_msg}"
    );
    assert_eq!(
        trailer(&v1_msg, "Aigit-Agent").as_deref(),
        Some("claude/5f3a9999"),
        "{v1_msg}"
    );

    let expect_w1 = json!({
        "name": "alice",
        "email": "alice@example.com",
        "machine": "my laptop",
        "machine_id": machine_id,
        "agent": "claude/5f3a9999",
    });
    assert_eq!(shown1["change"]["who"], expect_w1, "{shown1}");
    assert_eq!(shown1["version"]["who"], expect_w1, "{shown1}");
    assert_eq!(shown1["all_versions"][0]["who"], expect_w1, "{shown1}");

    let ls = lab.ok(&repo, &["ls"]);
    assert_eq!(ls["changes"][0]["who"], expect_w1, "{ls}");

    // Human-readable output formats as alice@my laptop/claude#5f3a.
    let show_txt = lab.text(&repo, &["show", &c1]);
    assert!(
        show_txt.contains("alice@my laptop/claude#5f3a"),
        "{show_txt}"
    );
    let ls_txt = lab.text(&repo, &["ls"]);
    assert!(ls_txt.contains("alice@my laptop/claude#5f3a"), "{ls_txt}");

    // Events for w1 carry `who`.
    let evs = lab.events();
    let opened1 = evs
        .iter()
        .find(|e| e["kind"] == "opened" && e["change"] == c1)
        .unwrap();
    let ver1 = evs
        .iter()
        .find(|e| e["kind"] == "version" && e["change"] == c1)
        .unwrap();
    assert_eq!(opened1["data"]["who"], expect_w1, "{opened1}");
    assert_eq!(ver1["data"]["who"], expect_w1, "{ver1}");

    // Unset machineName and omit AIGIT_AGENT: machine defaults to hostname, agent is null.
    lab.git(&repo, &["config", "--unset", "aigit.machineName"]);
    lab.set_line(&w2, "f.txt", 1, "conflicting edit");
    let p2 = lab.ok(&w2, &["publish"]);
    let c2 = p2["status"]["change"]["id"].as_str().unwrap().to_string();
    let v2 = p2["published"].as_str().unwrap().to_string();
    let v2_msg = lab.git(&repo, &["log", "-1", "--format=%B", &v2]);
    let m2_line = trailer(&v2_msg, "Aigit-Machine").expect("Aigit-Machine present");
    assert!(m2_line.starts_with(&format!("{machine_id} ")), "{m2_line}");
    let default_host = m2_line
        .strip_prefix(&format!("{machine_id} "))
        .unwrap()
        .to_string();
    assert!(!default_host.is_empty(), "{m2_line}");
    assert_eq!(trailer(&v2_msg, "Aigit-Agent"), None, "{v2_msg}");

    let shown2 = lab.ok(&repo, &["show", &c2]);
    let expect_w2 = json!({
        "name": "alice",
        "email": "alice@example.com",
        "machine": default_host,
        "machine_id": machine_id,
        "agent": null,
    });
    assert_eq!(shown2["change"]["who"], expect_w2, "{shown2}");
    assert_eq!(shown2["version"]["who"], expect_w2, "{shown2}");

    // Conflict status and human-readable conflict message show `who`.
    let st2 = lab.ok(&w2, &["status"]);
    let conflict_with_w1 = st2["status"]["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["with"] == c1)
        .expect("w2 conflicts with w1");
    assert_eq!(conflict_with_w1["who"], expect_w1, "{st2}");
    let st2_txt = lab.text(&w2, &["status"]);
    assert!(
        st2_txt.contains("和 alice@my laptop/claude#5f3a 的改动冲突"),
        "{st2_txt}"
    );
    let st1_txt = lab.text(&w1, &["status"]);
    assert!(
        st1_txt.contains(&format!("和 alice@{default_host} 的改动冲突")),
        "{st1_txt}"
    );

    // Changing agent on a later version updates change.who to the latest version.
    lab.git(&repo, &["config", "aigit.machineName", "my laptop"]);
    lab.set_line(&w1, "g.txt", 1, "second version");
    let p1b = lab.run(
        &w1,
        &["publish"],
        &[("AIGIT_AGENT", "codex/abcd1234")],
        None,
    );
    assert_eq!(p1b.code, 0, "{} {}", p1b.out, p1b.err);
    let shown1b = lab.ok(&repo, &["show", &c1]);
    assert_eq!(
        shown1b["all_versions"][0]["who"]["agent"],
        "claude/5f3a9999"
    );
    assert_eq!(shown1b["all_versions"][1]["who"]["agent"], "codex/abcd1234");
    assert_eq!(shown1b["change"]["who"]["agent"], "codex/abcd1234");

    // Land w1: hook input, landed event, and landing record all carry `who`.
    let expect_w1b = json!({
        "name": "alice",
        "email": "alice@example.com",
        "machine": "my laptop",
        "machine_id": machine_id,
        "agent": "codex/abcd1234",
    });
    let land = lab.run(&w1, &["land"], &[("AIGIT_AGENT", "codex/abcd1234")], None);
    assert_eq!(land.code, 0, "{} {}", land.out, land.err);
    assert!(landed(&land.json), "{}", land.out);

    let hook_json: Value = serde_json::from_str(&fs::read_to_string(&hook_in).unwrap()).unwrap();
    assert_eq!(hook_json["who"], expect_w1b, "{hook_json}");
    assert_eq!(hook_json["change"]["who"], expect_w1b, "{hook_json}");

    let shown_after = lab.ok(&repo, &["show", &c1]);
    assert_eq!(shown_after["landed"][0]["who"], expect_w1b, "{shown_after}");

    let landed_ev = lab
        .events()
        .into_iter()
        .find(|e| e["kind"] == "landed" && e["change"] == c1)
        .unwrap();
    assert_eq!(landed_ev["data"]["who"], expect_w1b, "{landed_ev}");
}

// 149. 落地提交照抄它落的那一版的 Aigit-Machine、Aigit-Agent；
// 从别的仓库推过来的版本落地、再把主干拉回去，名字都在；撤回提交写发起撤回的那一方的。
#[test]
fn acceptance_149_landing_copies_trailers_across_repos_and_revert_uses_initiator() {
    let lab = Lab::empty("names-149");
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

    // Clone C is created before the landing on center so pulling main advances its refs/aigit/main.
    let c = root.join("c");
    lab.git(
        &root,
        &["clone", "-q", center.to_str().unwrap(), c.to_str().unwrap()],
    );
    lab.quiet(&c, &["init"]);
    lab.quiet(&c, &["queue", "run"]);

    // Clone B publishes a version with bob / workstation / codex/ab12cd34.
    let b = root.join("b");
    lab.git(
        &root,
        &["clone", "-q", center.to_str().unwrap(), b.to_str().unwrap()],
    );
    lab.quiet(&b, &["init"]);
    lab.quiet(&b, &["queue", "run"]);
    lab.git(&b, &["config", "user.name", "bob"]);
    lab.git(&b, &["config", "user.email", "bob@example.com"]);
    lab.git(&b, &["config", "aigit.machineName", "workstation"]);
    lab.set_line(&b, "f.txt", 2, "from bob");
    let pub_b = lab.run(
        &b,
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
    let b_machine_id = lab.ok(&b, &["show", &change])["dir"]["machine"]
        .as_str()
        .unwrap()
        .to_string();

    // Push version to bare center, publish and land it there.
    lab.git(
        &b,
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
            &center,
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
    lab.quiet(&center, &["queue", "run"]);

    // Landing commit on center's main copied Aigit-Machine and Aigit-Agent.
    let landed_commit = lab.git(&center, &["rev-parse", MAIN]);
    let land_msg = lab.git(&center, &["log", "-1", "--format=%B", &landed_commit]);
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

    // Pull main back to B and to clone C (which never saw the version).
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

    // Clone C reads main before it has the version: without the version in this
    // center, it is cached as pending and promoted once `publish` records the
    // version, preserving the original landing's three-part `who`.
    let c_landed = || {
        let events = lab.ok(&c, &["events", "--limit", "1000"])["events"].clone();
        let events = events.as_array().unwrap().clone();
        events
            .into_iter()
            .find(|e| e["kind"] == "landed" && e["change"] == change)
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

// 150. AIGIT_AGENT 或 aigit.machineName 写法不对：记版本的命令报 bad_name，这一版不记。
#[test]
fn acceptance_150_bad_name_refused_and_nothing_recorded() {
    let lab = Lab::new("names-150");
    let repo = lab.repo();
    let w = lab.connect("w");
    lab.set_line(&w, "f.txt", 1, "edited");

    for bad_agent in [
        "claude",
        "/5f3a",
        "-claude/5f3a",
        "bad vendor/5f3a",
        "中文/5f3a",
        "claude/",
        "claude/5f3a\nnext",
    ] {
        let r = lab.run(&w, &["publish"], &[("AIGIT_AGENT", bad_agent)], None);
        assert_eq!(
            (r.code, r.json["error"].as_str()),
            (1, Some("bad_name")),
            "agent={bad_agent:?}: {} {}",
            r.out,
            r.err
        );
        let ls = lab.ok(&repo, &["ls", "--all"]);
        assert!(
            ls["changes"].as_array().unwrap().is_empty(),
            "no version recorded for {bad_agent:?}: {ls}"
        );
    }

    for bad_machine in ["bad\nname", "trailing\n", "cr\rname"] {
        lab.git(&repo, &["config", "aigit.machineName", bad_machine]);
        let r = lab.run(&w, &["publish"], &[], None);
        assert_eq!(
            (r.code, r.json["error"].as_str()),
            (1, Some("bad_name")),
            "machine={bad_machine:?}: {} {}",
            r.out,
            r.err
        );
        let ls = lab.ok(&repo, &["ls", "--all"]);
        assert!(
            ls["changes"].as_array().unwrap().is_empty(),
            "no version recorded for {bad_machine:?}: {ls}"
        );
    }

    // Kernel request also rejects commits with malformed Aigit-Machine / Aigit-Agent trailers.
    lab.git(&repo, &["config", "--unset", "aigit.machineName"]);
    let main = lab.main();
    let tree = lab.git(&repo, &["rev-parse", "aigit/main^{tree}"]);
    let change = "0123456789abcdef0123456789abcdef";
    for bad_trailer in ["Aigit-Agent: no-slash", "Aigit-Machine: onlyid"] {
        let msg = format!("bad\n\nAigit-Change: {change}\n{bad_trailer}\n");
        let commit = lab.git(&repo, &["commit-tree", &tree, "-p", &main, "-m", &msg]);
        let r = lab.request(json!({"op": "publish", "change": change, "commit": commit}));
        assert_eq!(
            (r.code, r.json["error"].as_str()),
            (1, Some("bad_name")),
            "{bad_trailer}: {}",
            r.out
        );
    }
    assert!(
        lab.ok(&repo, &["ls", "--all"])["changes"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

// 151. 早先没有这两行的版本：who 里机器和 agent 是 null，别的照常。
#[test]
fn acceptance_151_early_version_without_machine_or_agent_trailers() {
    let lab = Lab::new("names-151");
    let repo = lab.repo();
    let hook_in = lab.root.join("hook-minimal.json");
    lab.hook(&format!("cat > '{}'", hook_in.display()));

    let main = lab.main();
    let change = "abcdef0123456789abcdef0123456789";
    // Build a tree that actually changes f.txt, with a minimal commit message (only Aigit-Change, no machine/agent trailers).
    let commit = common::helper_version(&lab, change, &main, &main, "f.txt", "minimal content\n");
    let pub_r = lab.request(json!({"op": "publish", "change": change, "commit": commit}));
    assert_eq!(pub_r.code, 0, "{}", pub_r.out);

    let expected = json!({
        "name": "tester",
        "email": "tester@example.invalid",
        "machine": null,
        "machine_id": null,
        "agent": null,
    });
    let shown = lab.ok(&repo, &["show", change]);
    assert_eq!(shown["change"]["who"], expected, "{shown}");
    assert_eq!(shown["version"]["who"], expected, "{shown}");
    assert_eq!(shown["all_versions"][0]["who"], expected, "{shown}");

    let ls = lab.ok(&repo, &["ls"]);
    assert_eq!(ls["changes"][0]["who"], expected, "{ls}");

    let show_txt = lab.text(&repo, &["show", change]);
    assert!(
        show_txt.contains("tester") && !show_txt.contains("tester@"),
        "{show_txt}"
    );

    let evs = lab.events();
    let opened = evs
        .iter()
        .find(|e| e["kind"] == "opened" && e["change"] == change)
        .unwrap();
    let ver = evs
        .iter()
        .find(|e| e["kind"] == "version" && e["change"] == change)
        .unwrap();
    assert_eq!(opened["data"]["who"], expected, "{opened}");
    assert_eq!(ver["data"]["who"], expected, "{ver}");

    // Land it: hook gets null machine/agent, landing commit has neither trailer, landed record has null.
    let enq = lab.request(json!({"op": "enqueue", "change": change, "version": commit}));
    assert_eq!(enq.code, 0, "{}", enq.out);
    assert_eq!(lab.run(&repo, &["queue", "run"], &[], None).code, 0);

    let hook_json: Value = serde_json::from_str(&fs::read_to_string(&hook_in).unwrap()).unwrap();
    assert_eq!(hook_json["who"], expected, "{hook_json}");
    assert_eq!(hook_json["change"]["who"], expected, "{hook_json}");

    let land_msg = lab.git(&repo, &["log", "-1", "--format=%B", MAIN]);
    assert_eq!(trailer(&land_msg, "Aigit-Machine"), None, "{land_msg}");
    assert_eq!(trailer(&land_msg, "Aigit-Agent"), None, "{land_msg}");

    let shown_after = lab.ok(&repo, &["show", change]);
    assert_eq!(shown_after["landed"][0]["who"], expected, "{shown_after}");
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
    assert_eq!(bad_type.code, 1);
    assert_eq!(bad_type.json["error"], "usage", "{}", bad_type.out);
    let bad_agent = lab.request(json!({
        "op": "enqueue", "revert": landing1,
        "who": {"name": "a", "agent": "missing-slash"}
    }));
    assert_eq!(bad_agent.code, 1);
    assert_eq!(bad_agent.json["error"], "bad_name", "{}", bad_agent.out);
    for half in [
        json!({"name": "a", "email": "a@b", "machine": "laptop"}),
        json!({"name": "a", "email": "a@b", "machine_id": "1111222233334444"}),
    ] {
        let bad = lab.request(json!({"op": "enqueue", "revert": landing1, "who": half}));
        assert_eq!(bad.code, 1, "{}", bad.out);
        assert_eq!(bad.json["error"], "bad_name", "{}", bad.out);
    }

    // Single revert with remote `who`.
    let r1 = lab.request(json!({
        "op": "enqueue", "revert": landing1, "who": remote_who
    }));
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

    // Rollback (`--to`) with remote `who`.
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
