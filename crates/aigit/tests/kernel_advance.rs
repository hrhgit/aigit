//! Main moved to commits made outside the queue (`advance`), what counts as
//! a landing, and a center that does not land (`aigit.landHere`)
//! (docs/core/main-branch.md; docs/core/acceptance.md #177-#180).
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
}

// 178. `advance` 带 `base`（调用方看到的主干）：中心的主干已经不在它后面（中间被 git 退回过）就报
//      `rewound`，什么也不动，免得把退掉的提交送回去；主干在它后面又走了几步，照常并。
#[test]
fn advance_refuses_what_was_seen_before_main_was_put_back() {
    let lab = quiet_lab("advance-base");
    let start = lab.main();
    let c1 = commit(&lab, &start, 2, "c1", "c1");
    assert_eq!(advance(&lab, json!({"commit": c1})).code, 0);
    // Someone builds on c1, then main is put back to before it.
    let c2 = commit(&lab, &c1, 3, "c2", "c2");
    lab.git(&lab.repo(), &["update-ref", MAIN, &start]);
    let r = advance(&lab, json!({"commit": c2, "base": c1}));
    assert_eq!(r.json["error"], "rewound", "{}", r.out);
    assert_eq!(r.json["data"]["base"], c1.as_str(), "{}", r.out);
    assert_eq!(lab.main(), start, "c1 is not brought back");

    let c3 = commit(&lab, &start, 5, "c3", "c3");
    assert_eq!(advance(&lab, json!({"commit": c3})).code, 0);
    let c4 = commit(&lab, &start, 7, "c4", "c4");
    let r = advance(&lab, json!({"commit": c4, "base": start, "merge": true}));
    assert_eq!(r.json["merged"], true, "{}", r.out);
}

// 179. 主干上带落地说明行的提交，只有它说的那一版在这个中心里时才算落地：手写的、别处抄来的算外来
//      提交（`main_advanced.external`），没有 `landed`，排着的请求不动；那一版后来到了这个中心
//      （比如多机同步先跟上主干、后拿版本），这时才记成落地、说 `landed`。
#[test]
fn only_versions_the_center_has_are_landings() {
    let lab = quiet_lab("known-versions");
    let (_, change, entry) = queued(&lab, "a", 2, "a");
    // Written by hand: a version that is not there.
    let fake = "0".repeat(40);
    let msg = format!("hand\n\nAigit-Change: {change}\nAigit-Version: {fake}");
    let hand = commit(&lab, &lab.main(), 6, "hand", &msg);
    let r = advance(&lab, json!({"commit": hand, "landings": true}));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(last_moved(&lab)["data"]["external"], 1);
    assert_eq!(lab.count("landed", Some(&change)), 0);
    assert_eq!(
        lab.entry(entry["entry"].as_i64().unwrap())["state"],
        "queued"
    );

    // The version it names comes later: then it is the landing.
    let lab = quiet_lab("known-later");
    let change = "c".repeat(32);
    let made = format!("version from elsewhere\n\nAigit-Change: {change}");
    let other = commit(&lab, &lab.main(), 3, "b", &made);
    let msg = format!("land\n\nAigit-Change: {change}\nAigit-Version: {other}");
    let landing = commit(&lab, &lab.main(), 3, "b", &msg);
    assert_eq!(
        advance(&lab, json!({"commit": landing, "landings": true})).code,
        0
    );
    assert_eq!(lab.count("landed", Some(&change)), 0);
    let r = lab.request(json!({"op": "publish", "change": change, "commit": other}));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(lab.count("landed", Some(&change)), 1);
    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(shown["landed"][0]["main"], landing.as_str(), "{shown}");
}

// 180. `aigit.landHere` 设成 false 的中心不推进主干：hook 都放行了的请求也停在一边等，说明为什么；
//      `{"op":"main"}` 的 `lands` 是 false。推进主干的中心落了这一版、这里跟上它的主干时记成已落地。
#[test]
fn a_center_that_does_not_land_waits_for_the_one_that_does() {
    let lab = quiet_lab("land-here");
    lab.git(&lab.repo(), &["config", "aigit.landHere", "false"]);
    assert_eq!(lab.request(json!({"op": "main"})).json["lands"], false);
    let start = lab.main();
    let (_, change, entry) = queued(&lab, "a", 2, "a");
    let id = entry["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let now = lab.entry(id);
    assert_eq!(now["state"], "waiting", "{now}");
    assert!(
        now["detail"]["message"]
            .as_str()
            .unwrap()
            .contains("aigit.landHere"),
        "{now}"
    );
    assert_eq!(lab.main(), start, "main did not move");

    // Landed where main is moved: the same version, as a landing commit.
    let version = entry["version"].as_str().unwrap();
    let msg = format!("a 的改动\n\nAigit-Change: {change}\nAigit-Version: {version}");
    let landing = commit(&lab, &start, 2, "a", &msg);
    let r = advance(
        &lab,
        json!({"commit": landing, "base": start, "landings": true}),
    );
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(lab.entry(id)["state"], "landed");
    assert_eq!(lab.count("landed", Some(&change)), 1);
}
