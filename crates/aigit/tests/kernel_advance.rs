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

/// Make a merge commit with parents `(first, second)` carrying `text` on `line` of `f.txt`.
fn merge_commit(
    lab: &Lab,
    first: &str,
    second: &str,
    line: usize,
    text: &str,
    message: &str,
) -> String {
    let side = side(lab);
    let repo = lab.repo();
    for c in [first, second] {
        let here = format!("{c}^{{commit}}");
        if lab.git_code(&side, &["cat-file", "-e", &here]).0 != 0 {
            let fetch = format!("{c}:refs/from/{}", &c[..12]);
            lab.git(&side, &["fetch", "-q", repo.to_str().unwrap(), &fetch]);
        }
    }
    lab.git(&side, &["checkout", "-q", "-f", "--detach", first]);
    lab.set_line(&side, "f.txt", line, text);
    lab.git(&side, &["add", "f.txt"]);
    let tree = lab.git(&side, &["write-tree"]);
    lab.git(&side, &["reset", "-q", "--hard", "HEAD"]);
    let made = lab.git(
        &side,
        &[
            "commit-tree",
            &tree,
            "-p",
            first,
            "-p",
            second,
            "-m",
            message,
        ],
    );
    let push = format!("{made}:refs/side/{}", &made[..12]);
    lab.git(&side, &["push", "-q", repo.to_str().unwrap(), &push]);
    made
}

#[test]
fn advance_landings_from_vouches_reachable_landings_and_refuses_others() {
    let lab = quiet_lab("advance-landings-from");
    let start = lab.main();
    // Prepare a real landing commit `server_l1` on `start`, and a local outside commit `local_c`.
    let (_, change, entry) = queued(&lab, "a", 2, "from-server");
    let version = entry["version"].as_str().unwrap().to_string();
    let entry_id = entry["entry"].as_i64().unwrap();
    let land_msg = format!("server land\n\nAigit-Change: {change}\nAigit-Version: {version}");
    let server_l1 = commit(&lab, &start, 2, "from-server", &land_msg);
    let local_c = commit(&lab, &start, 2, "from-local", "local work");

    // Validation errors: combining `landings: true` + `landings_from`, bad type, missing commit.
    let both = advance(
        &lab,
        json!({"commit": server_l1, "landings": true, "landings_from": server_l1}),
    );
    assert_eq!(both.json["error"], "usage", "{}", both.out);
    let bad_type = advance(&lab, json!({"commit": local_c, "landings_from": 123}));
    assert_eq!(bad_type.json["error"], "usage", "{}", bad_type.out);
    let missing = advance(
        &lab,
        json!({"commit": local_c, "landings_from": "refs/aigit/no-such-ref"}),
    );
    assert_eq!(missing.json["error"], "not_found", "{}", missing.out);

    // Move main to `local_c` (an outside commit on local main).
    assert_eq!(advance(&lab, json!({"commit": local_c})).code, 0);
    assert_eq!(lab.main(), local_c);

    // Reversed merge (^1 = server_l1, ^2 = local_c) does NOT continue `local_c`'s first-parent
    // line: `landings_from` keeps `is_first_parent_ancestor` and refuses without `merge: true`.
    let reversed = merge_commit(&lab, &server_l1, &local_c, 2, "resolved", "reversed merge");
    let rev_res = advance(
        &lab,
        json!({"commit": reversed, "base": local_c, "landings_from": server_l1}),
    );
    assert_eq!(rev_res.json["error"], "not_fast_forward", "{}", rev_res.out);
    assert_eq!(lab.main(), local_c);

    // Local conflict-resolution merge (^1 = local_c, ^2 = server_l1): refused without
    // `landings_from`, accepted with `landings_from: server_l1`.
    let local_merge = merge_commit(&lab, &local_c, &server_l1, 2, "resolved", "merge server");
    let unvouched = advance(&lab, json!({"commit": local_merge, "base": local_c}));
    assert_eq!(
        unvouched.json["error"], "landing_outside",
        "{}",
        unvouched.out
    );
    assert_eq!(
        unvouched.json["data"]["commits"],
        json!([server_l1]),
        "{}",
        unvouched.out
    );

    // A forged commit on top of `local_merge` is still refused even with `landings_from: server_l1`,
    // and only the forged commit is reported (not `server_l1`).
    let forged_msg = "forged\n\nAigit-Change: deadbeef\nAigit-Version: 0123456789abcdef";
    let forged_after = commit(&lab, &local_merge, 5, "forged", forged_msg);
    let ref_after = advance(
        &lab,
        json!({"commit": forged_after, "base": local_c, "landings_from": server_l1}),
    );
    assert_eq!(
        ref_after.json["error"], "landing_outside",
        "{}",
        ref_after.out
    );
    assert_eq!(
        ref_after.json["data"]["commits"],
        json!([forged_after]),
        "{}",
        ref_after.out
    );
    assert_eq!(lab.main(), local_c);

    // A forged commit BEFORE the merge (^1 = forged_before, ^2 = server_l1) is also refused.
    let forged_before = commit(&lab, &local_c, 6, "forged2", forged_msg);
    let merge_with_forged = merge_commit(
        &lab,
        &forged_before,
        &server_l1,
        2,
        "resolved",
        "merge after forged",
    );
    let ref_before = advance(
        &lab,
        json!({"commit": merge_with_forged, "base": local_c, "landings_from": server_l1}),
    );
    assert_eq!(
        ref_before.json["error"], "landing_outside",
        "{}",
        ref_before.out
    );
    assert_eq!(
        ref_before.json["data"]["commits"],
        json!([forged_before]),
        "{}",
        ref_before.out
    );
    assert_eq!(lab.main(), local_c);

    // Clean conflict-resolution merge succeeds with `landings_from: server_l1`.
    let ok_merge = advance(
        &lab,
        json!({"commit": local_merge, "base": local_c, "landings_from": server_l1}),
    );
    assert_eq!(ok_merge.code, 0, "{}", ok_merge.out);
    assert_eq!(ok_merge.json["advanced"], true, "{}", ok_merge.out);
    assert_eq!(ok_merge.json["merged"], false, "{}", ok_merge.out);
    assert_eq!(lab.main(), local_merge);

    // First-parent vouched landing is recognized as a real landing by `reconcile`:
    // reset main back to `start`, build an external commit on top of `server_l1`, and advance
    // with `landings_from: server_l1`.
    lab.git(&lab.repo(), &["update-ref", MAIN, &start]);
    let after_l1 = commit(&lab, &server_l1, 8, "extra", "outside after server landing");
    let ok_fp = advance(
        &lab,
        json!({"commit": after_l1, "base": start, "landings_from": server_l1}),
    );
    assert_eq!(ok_fp.code, 0, "{}", ok_fp.out);
    assert_eq!(lab.main(), after_l1);
    assert_eq!(
        lab.entry(entry_id)["state"],
        "landed",
        "vouched first-parent landing should mark its request landed"
    );
    assert_eq!(lab.count("landed", Some(&change)), 1);
}

#[test]
fn main_request_exposes_mirror_and_landing_outside_reason() {
    let lab = quiet_lab("main-mirror-json");
    let repo = lab.repo();
    let m0 = lab.main();

    let info0 = lab.request(json!({"op": "main"}));
    assert_eq!(info0.code, 0, "{}", info0.out);
    assert_eq!(info0.json["mirror"]["branch"], "main", "{}", info0.out);
    assert_eq!(info0.json["mirror"]["at"], m0.as_str(), "{}", info0.out);
    assert_eq!(info0.json["mirror"]["state"], "level", "{}", info0.out);

    lab.write(&repo, "forged.txt", "x\n");
    lab.git(&repo, &["add", "forged.txt"]);
    let msg = "forged\n\nAigit-Change: 0123456789abcdef\nAigit-Version: 0123456789abcdef0123456789abcdef01234567\n";
    lab.git(&repo, &["commit", "-q", "-m", msg]);
    let tip = lab.git(&repo, &["rev-parse", "HEAD"]);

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

#[test]
fn invalid_land_here_config_rejects_landing_with_config_error() {
    let lab = quiet_lab("land-here-invalid");
    let start = lab.main();

    // 1. 非法布尔值：`op:"main"` 报 config 错；排队落地被拒绝（code="config"），主干不动。
    lab.git(&lab.repo(), &["config", "aigit.landHere", "not-a-bool"]);
    let main_err = lab.request(json!({"op": "main"}));
    assert_ne!(
        main_err.code, 0,
        "非法 landHere 时 main 应报错：{}",
        main_err.out
    );
    assert_eq!(main_err.json["error"], "config", "{}", main_err.out);

    let (_, _, entry) = queued(&lab, "a", 2, "bad-bool");
    let id = entry["entry"].as_i64().unwrap();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    let now = lab.entry(id);
    assert_eq!(now["state"], "rejected", "{now}");
    assert_eq!(now["detail"]["code"], "config", "{now}");
    assert_eq!(lab.main(), start, "非法 aigit.landHere 不得推进主干");

    // 2. 合法的 git 布尔值：空字符串为 false，非零整数（如 2）为 true。
    lab.git(&lab.repo(), &["config", "aigit.landHere", ""]);
    assert_eq!(lab.request(json!({"op": "main"})).json["lands"], false);
    lab.git(&lab.repo(), &["config", "aigit.landHere", "2"]);
    assert_eq!(lab.request(json!({"op": "main"})).json["lands"], true);
}

#[test]
fn config_landings_from_vouches_mirror_and_respects_missing_and_explicit() {
    let lab = quiet_lab("cfg-landings-from");
    let repo = lab.repo();
    let start = lab.main();
    let (_, change, entry) = queued(&lab, "a", 2, "from-server");
    let version = entry["version"].as_str().unwrap().to_string();
    let land_msg = format!("server land\n\nAigit-Change: {change}\nAigit-Version: {version}");
    let server_l1 = commit(&lab, &start, 2, "from-server", &land_msg);
    lab.git(
        &repo,
        &["update-ref", "refs/aigit/upstream/main", &server_l1],
    );

    // Local commit on `main`, then merge `refs/aigit/upstream/main` on `main`.
    lab.set_line(&repo, "f.txt", 9, "local-nine");
    lab.git(&repo, &["commit", "-q", "-am", "local nine"]);
    lab.ok(&repo, &["status", "--no-plugins"]);
    let local_c = lab.main();
    lab.git(
        &repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge server",
            "refs/aigit/upstream/main",
        ],
    );
    let merged_tip = lab.git(&repo, &["rev-parse", "HEAD"]);

    // 1. Unset config: mirror intake rejects the merge as `landing_outside`.
    let st0 = lab.ok(&repo, &["status", "--no-plugins"]);
    assert_eq!(st0["mirror"]["reason"], "landing_outside", "{st0}");
    assert_eq!(lab.main(), local_c);

    // 2. Config pointing to a missing ref behaves the same as unset.
    lab.git(
        &repo,
        &[
            "config",
            "aigit.landingsFrom",
            "refs/aigit/upstream/missing",
        ],
    );
    let r_missing = advance(&lab, json!({"commit": merged_tip, "base": local_c}));
    assert_eq!(
        r_missing.json["error"], "landing_outside",
        "{}",
        r_missing.out
    );

    // 3. Explicit `landings_from` overrides config (and missing explicit ref is still `not_found`).
    lab.git(
        &repo,
        &["config", "aigit.landingsFrom", "refs/aigit/upstream/main"],
    );
    let r_explicit_bad = advance(
        &lab,
        json!({"commit": merged_tip, "landings_from": "refs/aigit/no-such"}),
    );
    assert_eq!(
        r_explicit_bad.json["error"], "not_found",
        "{}",
        r_explicit_bad.out
    );

    // 4. With `aigit.landingsFrom` set to the existing upstream ref, mirror intake advances cleanly.
    let st1 = lab.ok(&repo, &["status", "--no-plugins"]);
    assert_eq!(st1["mirror"]["state"], "level", "{st1}");
    assert!(st1["mirror"]["reason"].is_null(), "{st1}");
    assert_eq!(lab.main(), merged_tip);
}

#[test]
fn config_landings_from_still_refuses_forged_local_commit() {
    let lab = quiet_lab("cfg-landings-from-forged");
    let repo = lab.repo();
    let start = lab.main();
    let (_, change, entry) = queued(&lab, "a", 2, "from-server");
    let version = entry["version"].as_str().unwrap().to_string();
    let land_msg = format!("server land\n\nAigit-Change: {change}\nAigit-Version: {version}");
    let server_l1 = commit(&lab, &start, 2, "from-server", &land_msg);
    lab.git(
        &repo,
        &["update-ref", "refs/aigit/upstream/main", &server_l1],
    );
    lab.git(
        &repo,
        &["config", "aigit.landingsFrom", "refs/aigit/upstream/main"],
    );

    lab.set_line(&repo, "f.txt", 9, "local-nine");
    lab.git(&repo, &["commit", "-q", "-am", "local nine"]);
    lab.ok(&repo, &["status", "--no-plugins"]);
    let local_c = lab.main();
    lab.git(
        &repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge server",
            "refs/aigit/upstream/main",
        ],
    );
    lab.set_line(&repo, "f.txt", 5, "forged");
    let forged_msg = "forged\n\nAigit-Change: deadbeef\nAigit-Version: 0123456789abcdef\n";
    lab.git(&repo, &["commit", "-q", "-am", forged_msg]);
    let forged_tip = lab.git(&repo, &["rev-parse", "HEAD"]);

    let st = lab.ok(&repo, &["status", "--no-plugins"]);
    assert_eq!(st["mirror"]["state"], "apart", "{st}");
    assert_eq!(st["mirror"]["reason"], "landing_outside", "{st}");
    assert_eq!(lab.main(), local_c);

    let adv = advance(&lab, json!({"commit": forged_tip, "base": local_c}));
    assert_eq!(adv.json["error"], "landing_outside", "{}", adv.out);
    assert_eq!(
        adv.json["data"]["commits"],
        json!([forged_tip]),
        "{}",
        adv.out
    );
}
