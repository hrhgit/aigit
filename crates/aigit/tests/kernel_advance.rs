//! Main moved to commits made outside the queue (`advance`) and what counts
//! as a landing (docs/core/main-branch.md; docs/core/acceptance/README.md #177-#179).
mod common;
use common::*;
use serde_json::{Value, json};
use std::path::PathBuf;

fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

/// A clone to make commits in with plain git; they reach the repository
/// as `refs/side/<n>`.
fn side(lab: &Lab) -> PathBuf {
    let side = lab.root.join("side");
    if !side.exists() {
        let repo = lab.repo();
        lab.git(
            &lab.root,
            &[
                "clone",
                "-q",
                repo.to_str().unwrap(),
                side.to_str().unwrap(),
            ],
        );
    }
    side
}

/// A commit on `from` that sets line `line` of `f.txt` to `text`, with
/// `message`; it is in the repository afterwards.
fn commit(lab: &Lab, from: &str, line: usize, text: &str, message: &str) -> String {
    let side = side(lab);
    let repo = lab.repo();
    let here = format!("{from}^{{commit}}");
    if lab.git_code(&side, &["cat-file", "-e", &here]).0 != 0 {
        let fetch = format!("{from}:refs/from");
        lab.git(&side, &["fetch", "-q", repo.to_str().unwrap(), &fetch]);
    }
    lab.git(&side, &["checkout", "-q", "--detach", from]);
    lab.set_line(&side, "f.txt", line, text);
    lab.git(&side, &["commit", "-q", "-am", message]);
    let made = lab.git(&side, &["rev-parse", "HEAD"]);
    let push = format!("HEAD:refs/side/{}", &made[..12]);
    lab.git(&side, &["push", "-q", repo.to_str().unwrap(), &push]);
    made
}

fn advance(lab: &Lab, req: Value) -> Run {
    let mut req = req;
    req["op"] = json!("advance");
    lab.request(req)
}

fn last_moved(lab: &Lab) -> Value {
    let all = lab.events();
    all.into_iter()
        .rfind(|e| e["kind"] == "main_advanced")
        .unwrap()
}

// 177. `advance` 把主干移到用 git 做的提交：主干是它的第一父提交时直接前进；已经在主干里什么也不做
//      （`advanced: false`）；分开了要 `merge: true` 才并，做一个第一父提交是主干的合并提交，不然报
//      `not_fast_forward`；冲突报 `conflict` 和文件；带落地说明行的提交报 `landing_outside`。都不动主干。
#[test]
fn advance_moves_main_by_the_rules_main_follows() {
    let lab = quiet_lab("advance");
    let start = lab.main();
    let one = commit(&lab, &start, 2, "one", "one");
    let r = advance(&lab, json!({"commit": one}));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(r.json["advanced"], true, "{}", r.out);
    assert_eq!(r.json["merged"], false, "{}", r.out);
    assert_eq!(lab.main(), one);
    assert_eq!(last_moved(&lab)["data"]["external"], 1);
    let again = advance(&lab, json!({"commit": one}));
    assert_eq!(again.json["advanced"], false, "{}", again.out);

    // Apart from main: merged only when asked, main first.
    let other = commit(&lab, &start, 9, "nine", "nine");
    let refused = advance(&lab, json!({"commit": other}));
    assert_eq!(refused.json["error"], "not_fast_forward", "{}", refused.out);
    assert_eq!(lab.main(), one);
    let r = advance(
        &lab,
        json!({"commit": other, "merge": true, "message": "并进来"}),
    );
    assert_eq!(r.json["merged"], true, "{}", r.out);
    let main = lab.main();
    assert_eq!(parents(&lab, &main), vec![one.clone(), other.clone()]);
    assert_eq!(lab.main_line("f.txt", 2), "one");
    assert_eq!(lab.main_line("f.txt", 9), "nine");

    // A conflict: nothing moves.
    let clash = commit(&lab, &start, 2, "two", "clash");
    let r = advance(&lab, json!({"commit": clash, "merge": true}));
    assert_eq!(r.json["error"], "conflict", "{}", r.out);
    assert_eq!(r.json["data"]["paths"], json!(["f.txt"]), "{}", r.out);
    assert_eq!(lab.main(), main);

    // Only the queue lands.
    let msg = "hand\n\nAigit-Change: 0123\nAigit-Version: 4567";
    let hand = commit(&lab, &main, 4, "hand", msg);
    let r = advance(&lab, json!({"commit": hand}));
    assert_eq!(r.json["error"], "landing_outside", "{}", r.out);
    assert_eq!(r.json["data"]["commits"], json!([hand]), "{}", r.out);
    assert_eq!(lab.main(), main);

    let rb_upto = commit(
        &lab,
        &main,
        4,
        "hand-upto",
        "hand\n\nAigit-Rollback-Upto: 0123",
    );
    let r = advance(&lab, json!({"commit": rb_upto}));
    assert_eq!(r.json["error"], "landing_outside", "{}", r.out);
    assert_eq!(r.json["data"]["commits"], json!([rb_upto]), "{}", r.out);
    assert!(
        r.json["message"]
            .as_str()
            .unwrap_or("")
            .contains("Aigit-Rollback-Upto"),
        "{}",
        r.out
    );
    assert_eq!(lab.main(), main);

    // Removed parameters (`landings`, `why`, and non-ff flag) and unknown keys return `usage`.
    let removed_flag = ["re", "wind"].concat();
    for (key, val) in [
        (removed_flag.as_str(), json!(true)),
        ("landings", json!(true)),
        ("why", json!("reason")),
        ("unknown_param", json!(1)),
    ] {
        let mut req = json!({"commit": main});
        req[key] = val;
        let bad = advance(&lab, req);
        assert_ne!(bad.code, 0, "{key}: {}", bad.out);
        assert_eq!(bad.json["error"], "usage", "{key}: {}", bad.out);
    }
}

// 178. `advance` 带 `expect.main`（调用方看到的主干）：中心的主干已经不在它后面（中间被 git 退回过）就报
//      `changed`，什么也不动，免得把退掉的提交送回去；主干在它后面又走了几步，照常并。
#[test]
fn advance_refuses_what_was_seen_before_main_was_put_back() {
    let lab = quiet_lab("advance-base");
    let start = lab.main();
    let c1 = commit(&lab, &start, 2, "c1", "c1");
    assert_eq!(advance(&lab, json!({"commit": c1})).code, 0);
    // Someone builds on c1, then main is put back to before it.
    let c2 = commit(&lab, &c1, 3, "c2", "c2");
    lab.git(&lab.repo(), &["update-ref", MAIN, &start]);
    // Removed `base` parameter returns `usage`.
    let old = advance(&lab, json!({"commit": c2, "base": c1}));
    assert_eq!(old.json["error"], "usage", "{}", old.out);
    let r = advance(&lab, json!({"commit": c2, "expect": {"main": c1}}));
    assert_eq!(r.json["error"], "changed", "{}", r.out);
    assert_eq!(r.json["data"]["main"], start.as_str(), "{}", r.out);
    assert_eq!(lab.main(), start, "c1 is not brought back");

    let c3 = commit(&lab, &start, 5, "c3", "c3");
    assert_eq!(advance(&lab, json!({"commit": c3})).code, 0);
    let c4 = commit(&lab, &start, 7, "c4", "c4");
    let r = advance(
        &lab,
        json!({"commit": c4, "expect": {"main": start}, "merge": true}),
    );
    assert_eq!(r.json["merged"], true, "{}", r.out);
}

// 179. 主干上带落地说明行的提交，只有它说的那一版在这个中心里时才算落地：手写的、别处抄来的算外来
//      提交（`main_advanced.external`），没有 `landed`，排着的请求不动；若那一版后来经 `publish`
//      补进中心，会补记成落地并发一次 `landed`。
#[test]
fn only_versions_the_center_has_are_landings() {
    let lab = quiet_lab("known-versions");
    lab.hook("cat > /dev/null; exit 0");
    let (_, change, entry) = queued(&lab, "a", 2, "a");
    // Written by hand: a version that is not there.
    let fake = "0".repeat(40);
    let msg = format!("hand\n\nAigit-Change: {change}\nAigit-Version: {fake}");
    let hand = commit(&lab, &lab.main(), 6, "hand", &msg);
    lab.git(&lab.repo(), &["update-ref", MAIN, &hand]);
    lab.quiet(&lab.repo(), &["ls"]);
    assert_eq!(last_moved(&lab)["data"]["external"], 1);
    assert_eq!(lab.count("landed", Some(&change)), 0);
    assert_eq!(
        lab.entry(entry["entry"].as_i64().unwrap())["state"],
        "queued"
    );

    // When a landing arrives before its version, `trunk_landings` caches it and
    // `publish` promotes it to `landings`, emitting `landed` once.
    let lab = quiet_lab("known-later");
    let change = "c".repeat(32);
    let made = format!("version from elsewhere\n\nAigit-Change: {change}");
    let other = commit(&lab, &lab.main(), 3, "b", &made);
    let msg = format!("land\n\nAigit-Change: {change}\nAigit-Version: {other}");
    let landing = commit(&lab, &lab.main(), 3, "b", &msg);
    lab.git(&lab.repo(), &["update-ref", MAIN, &landing]);
    lab.quiet(&lab.repo(), &["ls"]);
    assert_eq!(lab.count("landed", Some(&change)), 0);
    let r = lab.request(json!({"op": "publish", "change": change, "commit": other}));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(lab.count("landed", Some(&change)), 1);
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    let landed = shown["landed"].as_array().unwrap();
    assert_eq!(landed.len(), 1, "{shown}");
    assert_eq!(landed[0]["main"], landing.as_str());
    assert_eq!(landed[0]["version"], other.as_str());
    // Re-publishing the same version is idempotent and does not emit a second `landed`.
    let again = lab.request(json!({"op": "publish", "change": change, "commit": other}));
    assert_eq!(again.code, 0, "{}", again.out);
    assert_eq!(lab.count("landed", Some(&change)), 1);
}

#[test]
fn main_request_exposes_mirror_and_landing_outside_reason() {
    let lab = quiet_lab("main-mirror-json");
    let repo = lab.repo();
    let m0 = lab.main();

    let info0 = lab.request(json!({"op": "main"}));
    assert_eq!(info0.code, 0, "{}", info0.out);
    assert!(info0.json.get("lands").is_none(), "{}", info0.out);
    assert_eq!(info0.json["mirror"]["branch"], "main", "{}", info0.out);
    assert_eq!(info0.json["mirror"]["at"], m0.as_str(), "{}", info0.out);
    assert_eq!(info0.json["mirror"]["state"], "level", "{}", info0.out);

    lab.write(&repo, "forged.txt", "x\n");
    lab.git(&repo, &["add", "forged.txt"]);
    let msg = "forged\n\nAigit-Change: 0123456789abcdef\nAigit-Version: 0123456789abcdef0123456789abcdef01234567\n";
    lab.git(&repo, &["commit", "-q", "-m", msg]);
    let tip = lab.git(&repo, &["rev-parse", "HEAD"]);

    // Run a normal command first so `mirror::align` inspects the forged commit
    // and records `landing_outside`; raw `aigit request` does not align `main`.
    lab.quiet(&repo, &["ls"]);
    let info1 = lab.request(json!({"op": "main"}));
    assert_eq!(info1.code, 0, "{}", info1.out);
    assert_eq!(info1.json["main"], m0.as_str(), "{}", info1.out);
    assert_eq!(info1.json["mirror"]["at"], tip.as_str(), "{}", info1.out);
    assert_eq!(info1.json["mirror"]["state"], "apart", "{}", info1.out);
    assert_eq!(
        info1.json["mirror"]["reason"], "landing_outside",
        "{}",
        info1.out
    );
    assert_eq!(info1.json["mirror"]["alarm"], true, "{}", info1.out);
}
