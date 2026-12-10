//! Three-part names (owner, machine, agent): docs/core/names.md,
//! docs/core/acceptance/requests-and-plugins.md #148-#151.
#[path = "../common/mod.rs"]
mod common;
mod cross_repo;

use common::{Lab, MAIN, landed};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

pub(crate) fn trailer(msg: &str, key: &str) -> Option<String> {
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

fn verify_w1_initial_publish(lab: &Lab, repo: &Path, w1: &Path) -> (String, String, Value) {
    lab.set_line(w1, "f.txt", 1, "alice edit");
    let p1 = lab.run(
        w1,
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

    let v1_msg = lab.git(repo, &["log", "-1", "--format=%B", &v1]);
    let shown1 = lab.ok(repo, &["show", &c1]);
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
    assert_eq!(lab.ok(repo, &["ls"])["changes"][0]["who"], expect_w1);
    assert!(
        lab.text(repo, &["show", &c1])
            .contains("alice@my laptop/claude#5f3a")
    );
    assert!(
        lab.text(repo, &["ls"])
            .contains("alice@my laptop/claude#5f3a")
    );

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
    (c1, machine_id, expect_w1)
}

fn verify_w2_defaults_and_conflict(
    lab: &Lab,
    repo: &Path,
    w1: &Path,
    w2: &Path,
    c1: &str,
    machine_id: &str,
    expect_w1: &Value,
) {
    lab.git(repo, &["config", "--unset", "aigit.machineName"]);
    lab.set_line(w2, "f.txt", 1, "conflicting edit");
    let p2 = lab.ok(w2, &["publish"]);
    let c2 = p2["status"]["change"]["id"].as_str().unwrap().to_string();
    let v2 = p2["published"].as_str().unwrap().to_string();
    let v2_msg = lab.git(repo, &["log", "-1", "--format=%B", &v2]);
    let m2_line = trailer(&v2_msg, "Aigit-Machine").expect("Aigit-Machine present");
    assert!(m2_line.starts_with(&format!("{machine_id} ")), "{m2_line}");
    let default_host = m2_line
        .strip_prefix(&format!("{machine_id} "))
        .unwrap()
        .to_string();
    assert!(!default_host.is_empty(), "{m2_line}");
    assert_eq!(trailer(&v2_msg, "Aigit-Agent"), None, "{v2_msg}");

    let shown2 = lab.ok(repo, &["show", &c2]);
    let expect_w2 = json!({
        "name": "alice",
        "email": "alice@example.com",
        "machine": default_host,
        "machine_id": machine_id,
        "agent": null,
    });
    assert_eq!(shown2["change"]["who"], expect_w2, "{shown2}");
    assert_eq!(shown2["version"]["who"], expect_w2, "{shown2}");

    let st2 = lab.ok(w2, &["status"]);
    let conflict_with_w1 = st2["status"]["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["with"] == c1)
        .expect("w2 conflicts with w1");
    assert_eq!(&conflict_with_w1["who"], expect_w1, "{st2}");
    let st2_txt = lab.text(w2, &["status"]);
    assert!(
        st2_txt.contains("和 alice@my laptop/claude#5f3a 的改动冲突"),
        "{st2_txt}"
    );
    let st1_txt = lab.text(w1, &["status"]);
    assert!(
        st1_txt.contains(&format!("和 alice@{default_host} 的改动冲突")),
        "{st1_txt}"
    );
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
    let (c1, machine_id, expect_w1) = verify_w1_initial_publish(&lab, &repo, &w1);
    verify_w2_defaults_and_conflict(&lab, &repo, &w1, &w2, &c1, &machine_id, &expect_w1);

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
    assert_eq!(lab.ok(&repo, &["ls"])["changes"][0]["who"], expected);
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
