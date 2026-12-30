//! Settling queue entries from what reaches main (复审二轮 R-03/R-04/R-11).
use super::{ask, commit_tree, landing_msg, tree_of};
use crate::common::{Lab, aigit_bin, helper_version};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::process::Stdio;

const CHANGE: &str = "22222222222222222222222222222222";

/// A version of `CHANGE` adding `file` on main, published. Returns main and the version.
fn published(lab: &Lab, file: &str, content: &str) -> (String, String) {
    let m0 = lab.main();
    let version = helper_version(lab, CHANGE, &m0, &m0, file, content);
    ask(
        lab,
        json!({"op": "publish", "change": CHANGE, "commit": version}),
    );
    (m0, version)
}

fn queue_entry(lab: &Lab, entry: &Value) -> Value {
    ask(lab, json!({"op": "queue", "entry": entry}))["entries"][0].clone()
}

/// A commit of `tree` on `parent` whose id `wanted` takes. Messages `msg(n)`
/// are tried 256 at a time, all written by one git process, so even a
/// candidate id near either end is matched quickly and always.
fn commit_where(
    lab: &Lab,
    tree: &str,
    parent: &str,
    msg: impl Fn(usize) -> String,
    wanted: impl Fn(&str) -> bool,
) -> String {
    let dir = lab.root.join("tries");
    fs::create_dir_all(&dir).unwrap();
    let who = "tester <tester@example.invalid> 1700000000 +0000";
    for batch in 0..256 {
        let mut paths = String::new();
        for i in 0..256 {
            let path = dir.join(i.to_string());
            let body = format!(
                "tree {tree}\nparent {parent}\nauthor {who}\ncommitter {who}\n\n{}",
                msg(batch * 256 + i)
            );
            fs::write(&path, body).unwrap();
            paths.push_str(&format!("{}\n", path.display()));
        }
        let mut git = lab
            .command("git", &lab.repo())
            .args(["hash-object", "-t", "commit", "-w", "--stdin-paths"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = git.stdin.take().unwrap();
        stdin.write_all(paths.as_bytes()).unwrap();
        drop(stdin);
        let out = git.wait_with_output().unwrap();
        assert!(out.status.success(), "git hash-object");
        let ids = String::from_utf8(out.stdout).unwrap();
        if let Some(id) = ids.lines().find(|id| wanted(id)) {
            return id.to_string();
        }
    }
    panic!("no commit id as wanted in 65536 tries");
}

// 同一版本的外部落地和排队条目的候选同一批到达主干：条目由正好是它候选的那次
// 落地结清，候选和已有结论都留着，两条 landed 事件的条目号各归其主。两次落地的
// 提交号谁大谁小都一样（复审 R-03）。
#[test]
fn entry_settles_on_its_own_candidate_when_an_external_copy_arrives_with_it() {
    for external_first in [true, false] {
        settle_with_external_copy(external_first);
    }
}

fn settle_with_external_copy(external_first: bool) {
    let lab = Lab::new(if external_first {
        "r03-external-first"
    } else {
        "r03-candidate-first"
    });
    let (m0, version) = published(&lab, "dup.txt", "hello\n");
    lab.name_plugin("aigit.preLand", "ci");
    lab.name_plugin("aigit.preLand", "lint");
    let queued = ask(
        &lab,
        json!({"op": "enqueue", "change": CHANGE, "version": version}),
    );
    assert_eq!(queued["state"], "queued", "{queued}");
    let candidate = queued["candidate"].as_str().unwrap().to_string();
    let said = ask(
        &lab,
        json!({"op": "verdict", "by": "ci", "commit": candidate, "decision": "pass"}),
    );
    assert_eq!(said["used"], true, "{said}");

    // A copy of the same version landed elsewhere, ordered against the candidate as asked.
    let tree = tree_of(&lab, &candidate);
    let external = commit_where(
        &lab,
        &tree,
        &m0,
        |n| landing_msg(&format!("external copy {n}"), CHANGE, &version),
        |c| (c < candidate.as_str()) == external_first,
    );
    let side = commit_tree(&lab, &tree, &[&candidate, &external], "side merge");
    let top = commit_tree(&lab, &tree, &[&m0, &side], "shared advance");
    let advanced = ask(
        &lab,
        json!({"op": "advance", "commit": top, "shared": true}),
    );
    assert_eq!(advanced["advanced"], true, "{advanced}");

    let settled = queue_entry(&lab, &queued["entry"]);
    assert_eq!(settled["state"], "landed", "{settled}");
    assert_eq!(
        settled["candidate"], candidate,
        "external_first={external_first}: settled on the other landing: {settled}"
    );
    let verdicts: Vec<(String, String)> = crate::common::native_json_rows(&lab, 26)
        .into_iter()
        .filter_map(|(key, value)| {
            let parts = crate::common::native_key_texts(&key, 2);
            (parts[0] == candidate).then(|| {
                (
                    value["by"].as_str().unwrap().to_owned(),
                    match value["decision"].as_str().unwrap() {
                        "Pass" => "pass".to_owned(),
                        "Fail" => "fail".to_owned(),
                        "Pending" => "pending".to_owned(),
                        other => other.to_owned(),
                    },
                )
            })
        })
        .collect();
    assert_eq!(verdicts, vec![("ci".to_string(), "pass".to_string())]);
    let landed: Vec<(Value, Value)> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "landed")
        .map(|e| (e["data"]["main"].clone(), e["data"]["entry"].clone()))
        .collect();
    assert!(
        landed.contains(&(json!(candidate), queued["entry"].clone()))
            && landed.contains(&(json!(external), Value::Null)),
        "external_first={external_first}: {landed:?}"
    );
}

// 排队落地、撤回、在外面重新落同一版本之后再排这个版本：回答指的是外面重落的
// 那次（候选是新的落地提交），不是已撤回的旧条目（复审 R-04）。
#[test]
fn enqueue_after_revert_and_external_relanding_answers_with_the_relanding() {
    let lab = Lab::new("r04-relanding");
    let (_, version) = published(&lab, "ext2.txt", "two\n");
    let enqueue = json!({"op": "enqueue", "change": CHANGE, "version": version});
    let first = ask(&lab, enqueue.clone());
    assert_eq!(first["state"], "landed", "{first}");
    let landing = first["candidate"].as_str().unwrap().to_string();
    let revert = ask(&lab, json!({"op": "enqueue", "revert": landing}));
    assert_eq!(revert["state"], "landed", "{revert}");
    let reverted = revert["candidate"].as_str().unwrap();

    let again = commit_tree(
        &lab,
        &tree_of(&lab, &landing),
        &[reverted],
        &landing_msg("external relanding", CHANGE, &version),
    );
    let advanced = ask(
        &lab,
        json!({"op": "advance", "commit": again, "shared": true}),
    );
    assert_eq!(advanced["advanced"], true, "{advanced}");

    let answer = ask(&lab, enqueue);
    assert_eq!(answer["state"], "landed", "{answer}");
    assert_eq!(
        answer["candidate"], again,
        "answer names the reverted landing: {answer}"
    );
    assert_eq!(answer["entry"], Value::Null, "{answer}");
}

// enqueue 写进库、还没写候选就被杀掉（候选为空），随后同一版本在外面落了：
// 之后的 advance {shared:true}、main、cancel 都照常，条目由外面那次落地结清
// （复审 R-11）。
#[test]
fn entry_without_candidate_is_settled_by_an_external_landing() {
    let lab = Lab::new("r11-no-candidate");
    let repo = lab.repo();
    let (m0, version) = published(&lab, "c.txt", "crash\n");
    let gate = lab.root.join("gate");
    std::fs::create_dir_all(&gate).unwrap();
    let mut enqueue = lab
        .command(aigit_bin(), &repo)
        .args(["--json", "request"])
        .env("AIGIT_NO_RUNNER", "1")
        .env(
            "AIGIT_TEST_PAUSE",
            format!("before_merge_onto={}", gate.display()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let req = json!({"protocol": 2, "op": "enqueue", "change": CHANGE, "version": version});
    let mut stdin = enqueue.stdin.take().unwrap();
    stdin.write_all(req.to_string().as_bytes()).unwrap();
    drop(stdin);
    lab.wait_until("enqueue to stop before making its candidate", || {
        gate.join("reached").exists() || enqueue.try_wait().unwrap().is_some()
    });
    assert!(gate.join("reached").exists(), "enqueue never paused");
    enqueue.kill().unwrap();
    enqueue.wait().unwrap();
    let rows: Vec<(i64, Option<String>, Option<String>)> =
        crate::common::native_json_rows(&lab, 20)
            .into_iter()
            .map(|(_, value)| {
                (
                    value["entry"].as_i64().unwrap(),
                    value["outcome"].as_str().map(str::to_owned),
                    value["candidate"].as_str().map(str::to_owned),
                )
            })
            .collect();
    assert_eq!(
        rows,
        vec![(1, None, None)],
        "entry left without a candidate"
    );
    let external = commit_tree(
        &lab,
        &tree_of(&lab, &version),
        &[&m0],
        &landing_msg("external landing", CHANGE, &version),
    );
    let advanced = ask(
        &lab,
        json!({"op": "advance", "commit": external, "shared": true}),
    );
    assert_eq!(advanced["advanced"], true, "{advanced}");
    assert_eq!(ask(&lab, json!({"op": "main"}))["main"], external);
    let settled = queue_entry(&lab, &json!(1));
    assert_eq!(
        (&settled["state"], &settled["candidate"]),
        (&json!("landed"), &json!(external)),
        "{settled}"
    );
    let cancel = lab.request(json!({"op": "cancel", "entry": 1}));
    assert_ne!(cancel.json["error"], "db", "{}", cancel.out);
    assert_eq!(cancel.code, 0, "{} {}", cancel.out, cancel.err);
}
