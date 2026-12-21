//! Taking one landing back out of main (docs/core/merge.md, "撤回一次落地";
//! docs/core/acceptance/README.md #94-#100, #119-#121).
#[path = "../common/mod.rs"]
mod common;
mod to;

use aigit_store::{Database, Durability};
use common::{Lab, MAIN};
use serde_json::{Value, json};

/// Change line `n` in a new directory and land it; returns the change.
fn land(lab: &Lab, name: &str, n: usize, text: &str) -> String {
    let w = lab.connect(name);
    lab.set_line(&w, "f.txt", n, text);
    let change = {
        lab.ok(&w, &["publish"]);
        lab.change(&w)
    };
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    lab.settle();
    change
}

fn show(lab: &Lab, change: &str) -> Value {
    lab.quiet(&lab.repo(), &["show", change])
}

/// Live landing SHA of `change` (most recent non-reverted landing).
fn live_landing_of(lab: &Lab, change: &str) -> String {
    let shown = show(lab, change);
    shown["landed"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|l| l["reverted"].is_null())
        .and_then(|l| l["main"].as_str())
        .unwrap_or_else(|| panic!("no live landing for {change}: {shown}"))
        .to_string()
}

fn revert(lab: &Lab, req: Value) -> Value {
    let landing = if let Some(l) = req["landing"].as_str() {
        l.to_string()
    } else if let Some(c) = req["change"].as_str() {
        live_landing_of(lab, c)
    } else {
        panic!("revert helper needs change or landing: {req}");
    };
    let mut ask = json!({"op": "enqueue", "revert": landing});
    if let Some(m) = req.get("message") {
        ask["message"] = m.clone();
    }
    let r = lab.request(ask);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    r.json
}

fn run(lab: &Lab) {
    lab.settle();
}

fn delete_version_records(lab: &Lab) {
    // Remove the version and change records with their derived indexes.
    const CHANGE: u8 = 2;
    const OPEN: u8 = 3;
    const DIR: u8 = 4;
    const HEAD: u8 = 5;
    const VERSION: u8 = 6;
    const BY_CHANGE: u8 = 7;
    const OPENED: u8 = 18;
    let db = Database::open(&lab.data().join("state.db"), false).unwrap();
    db.write(Durability::Buffered, |db| -> std::io::Result<()> {
        for tag in [CHANGE, OPEN, DIR, HEAD, VERSION, BY_CHANGE, OPENED] {
            for (key, _) in db.scan(&[tag]..&[tag + 1], false, usize::MAX)? {
                db.delete(key);
            }
        }
        Ok(())
    })
    .unwrap();
}

#[test]
fn a_landing_is_taken_back_and_the_change_opens_again() {
    let lab = Lab::new("revert");
    let c1 = land(&lab, "w1", 2, "two");
    assert_eq!(show(&lab, &c1)["change"]["state"], "closed");
    let landing = show(&lab, &c1)["landed"][0]["main"]
        .as_str()
        .unwrap()
        .to_string();

    let entry = revert(&lab, json!({"change": c1}));
    assert_eq!(entry["reverts"], landing.as_str());
    assert_eq!(entry["state"], "landed");
    run(&lab);

    assert_eq!(lab.main_line("f.txt", 2), "2", "the landing is undone");
    assert_eq!(
        lab.commits_on_main(),
        3,
        "by a new commit: main keeps its history"
    );
    let shown = show(&lab, &c1);
    assert_eq!(shown["change"]["close_reason"], "reverted", "{shown}");
    assert_eq!(shown["landed"][0]["reverted"], lab.main());
    assert_eq!(
        lab.entry(entry["entry"].as_i64().unwrap())["state"],
        "landed"
    );
    assert_eq!(lab.count("reverted", Some(&c1)), 1);
    let said = lab
        .events()
        .into_iter()
        .find(|e| e["kind"] == "reverted")
        .unwrap();
    assert_eq!(said["data"]["landing"], landing.as_str());
    assert_eq!(said["data"]["reopened"], true);
}

#[test]
fn taking_back_a_landing_keeps_what_landed_after_it() {
    let lab = Lab::new("revert-keep");
    let c1 = land(&lab, "w1", 2, "two");
    let _c2 = land(&lab, "w2", 8, "eight");
    revert(&lab, json!({"change": c1}));
    run(&lab);
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert_eq!(lab.main_line("f.txt", 8), "eight");
}

#[test]
fn a_landing_that_later_work_built_on_is_not_taken_back_by_force() {
    let lab = Lab::new("revert-built-on");
    let c1 = land(&lab, "w1", 2, "two");
    land(&lab, "w2", 2, "two, and more");
    let before = lab.main();
    let entry = revert(&lab, json!({"change": c1}));
    run(&lab);
    let done = lab.entry(entry["entry"].as_i64().unwrap());
    assert_eq!(done["state"], "rejected", "{done}");
    assert_eq!(done["reason"], "conflict");
    assert_eq!(done["detail"]["paths"], json!(["f.txt"]));
    assert_eq!(lab.main(), before, "main is left as it was");
    assert_eq!(show(&lab, &c1)["change"]["state"], "closed");
}

#[test]
fn a_landing_is_taken_back_once() {
    let lab = Lab::new("revert-once");
    let c1 = land(&lab, "w1", 2, "two");
    let landing = show(&lab, &c1)["landed"][0]["main"]
        .as_str()
        .unwrap()
        .to_string();
    lab.hook("cat > /dev/null; exit 0");
    let a = revert(&lab, json!({"landing": landing}));
    let b = revert(&lab, json!({"change": c1}));
    assert_eq!(a["entry"], b["entry"], "asking twice is one request");
    run(&lab);
    assert_eq!(lab.commits_on_main(), 3);

    let again = lab.request(json!({"op": "enqueue", "revert": landing}));
    assert_ne!(again.code, 0);
    assert_eq!(again.json["error"], "reverted", "{}", again.out);
    // With nothing of the change left in effect, CLI `revert <change>` reports `not_found`.
    let none = lab.run(&lab.repo(), &["revert", "--no-wait", &c1], &[], None);
    assert_eq!(none.json["error"], "not_found", "{}", none.out);

    // A second commit on main that names the same landing takes nothing more back.
    lab.settle();
    let repo = lab.repo();
    let message = format!("again\n\nAigit-Revert: {landing}");
    lab.git(&repo, &["commit", "-q", "--allow-empty", "-m", &message]);
    lab.git(&repo, &["update-ref", MAIN, "HEAD"]);
    run(&lab);
    assert_eq!(lab.count("reverted", Some(&c1)), 1);
    let moved: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "main_advanced")
        .collect();
    let last = moved.last().unwrap();
    assert_eq!(last["data"]["external"], 1, "a commit from outside: {last}");
}

#[test]
fn a_revert_waiting_in_line_is_not_taken_for_a_landing_of_the_change() {
    // The change landed a part and goes on. Asking for the rest to land while
    // the revert of that part waits makes a request of its own.
    let lab = Lab::new("revert-apart");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.quiet(&w, &["land", "--no-wait"]);
    lab.set_line(&w, "f.txt", 8, "eight");
    lab.quiet(&w, &["publish"]);
    run(&lab);
    let c1 = lab.change(&w);
    assert_eq!(show(&lab, &c1)["change"]["state"], "open");

    lab.hook("cat > /dev/null; exit 0");
    let r = revert(&lab, json!({"change": c1}));
    let l = lab.quiet(&w, &["land", "--no-wait"]);
    assert_ne!(l["entry"]["entry"], r["entry"], "{l}");
    assert!(l["entry"]["reverts"].is_null(), "{l}");
    run(&lab);
    assert_eq!(lab.entry(r["entry"].as_i64().unwrap())["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert_eq!(lab.main_line("f.txt", 8), "eight");
}

#[test]
fn a_revert_waiting_in_line_survives_main_being_put_back() {
    // Main is put back with git to before a later landing. Reading it again
    // finds the first landing anew; the revert of it still waits its turn.
    let lab = Lab::new("revert-reset");
    let c1 = land(&lab, "w1", 2, "two");
    let first = lab.main();
    land(&lab, "w2", 8, "eight");
    lab.hook("cat > /dev/null; exit 0");
    let r = revert(&lab, json!({"change": c1}));
    lab.git(&lab.repo(), &["update-ref", MAIN, &first]);
    lab.git(&lab.repo(), &["reset", "-q", "--hard", &first]);
    run(&lab);
    let done = lab.entry(r["entry"].as_i64().unwrap());
    assert_eq!(done["state"], "landed", "{done}");
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert_eq!(lab.count("reverted", Some(&c1)), 1);
}

#[test]
fn the_pre_land_hook_is_told_what_is_taken_back() {
    let lab = Lab::new("revert-hook");
    let c1 = land(&lab, "w1", 2, "two");
    let landing = show(&lab, &c1)["landed"][0]["main"]
        .as_str()
        .unwrap()
        .to_string();
    let seen = lab.root.join("seen.json");
    lab.hook(&format!(
        "cat > '{}'\necho '{{\"decision\":\"deny\",\"reason\":\"not now\"}}'",
        seen.display()
    ));
    let entry = revert(&lab, json!({"change": c1}));
    run(&lab);
    let input: Value = serde_json::from_str(&std::fs::read_to_string(&seen).unwrap()).unwrap();
    assert_eq!(input["reverts"], landing.as_str());
    assert_eq!(input["change"]["id"], c1.as_str());
    let done = lab.entry(entry["entry"].as_i64().unwrap());
    assert_eq!(done["state"], "rejected");
    assert_eq!(done["reason"], "hook");
    assert_eq!(lab.main_line("f.txt", 2), "two");
}

#[test]
fn an_interrupted_revert_is_recorded_once() {
    for point in ["after_candidate", "before_land", "after_land"] {
        let lab = Lab::new(&format!("revert-{point}"));
        let c1 = land(&lab, "w1", 2, "two");
        let landing = live_landing_of(&lab, &c1);
        let ask = json!({"protocol": 2, "op": "enqueue", "revert": landing}).to_string();
        let crashed = lab.run(
            &lab.repo(),
            &["request"],
            &[("AIGIT_FAILPOINT", point), ("AIGIT_NO_RUNNER", "1")],
            Some(&ask),
        );
        assert_eq!(crashed.code, 86, "{point}");
        run(&lab);
        assert_eq!(lab.commits_on_main(), 3, "{point}: taken back exactly once");
        assert_eq!(lab.main_line("f.txt", 2), "2");
        assert_eq!(lab.count("reverted", Some(&c1)), 1, "{point}");
        assert_eq!(show(&lab, &c1)["change"]["close_reason"], "reverted");
    }
}

#[test]
fn the_directory_on_main_follows_the_revert() {
    let lab = Lab::new("revert-follow");
    let c1 = land(&lab, "w1", 2, "two");
    lab.settle();
    revert(&lab, json!({"change": c1}));
    run(&lab);
    assert_eq!(lab.branch_main(), lab.main());
    assert_eq!(lab.line(&lab.repo(), "f.txt", 2), "2");
}

/// The commit a change landed as, the first time.
fn landing_of(lab: &Lab, change: &str) -> String {
    show(lab, change)["landed"][0]["main"]
        .as_str()
        .unwrap()
        .to_string()
}

// 撤回之后又要求重落同一版，还没处理时主干被改写（撤回之后的一个提交换了）：重读主干不把这次
// 请求当成已经落了（它对上的那次落地已被撤回），照常处理。
#[test]
fn a_landing_asked_for_again_is_not_taken_as_landed_when_main_is_read_again() {
    let lab = Lab::new("revert-again-rescan");
    lab.no_follow();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let entry = lab.quiet(&w, &["land", "--no-wait"]);
    let c1 = entry["entry"]["change"].as_str().unwrap().to_owned();
    lab.settle();
    let version = show(&lab, &c1)["landed"][0]["version"]
        .as_str()
        .unwrap()
        .to_string();
    revert(&lab, json!({"change": c1}));
    run(&lab);
    assert_eq!(lab.main_line("f.txt", 2), "2");
    let repo = lab.repo();
    let reverted = lab.main();
    let tree = lab.git(&repo, &["rev-parse", &format!("{reverted}^{{tree}}")]);
    let plain = lab.git(
        &repo,
        &["commit-tree", &tree, "-p", &reverted, "-m", "plain"],
    );
    lab.git(&repo, &["update-ref", MAIN, &plain]);
    lab.quiet(&repo, &["ls"]);

    lab.hook("cat > /dev/null; exit 0");
    let r = lab.request(json!({"op": "enqueue", "change": c1, "version": version}));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let entry = r.json["entry"].as_i64().unwrap();
    // The commit after the revert is replaced: main is read again from the start.
    let other = lab.git(
        &repo,
        &["commit-tree", &tree, "-p", &reverted, "-m", "plain, again"],
    );
    lab.git(&repo, &["update-ref", MAIN, &other]);
    run(&lab);
    let done = lab.entry(entry);
    assert_eq!(done["state"], "landed", "{done}");
    assert!(
        !done["candidate"].is_null(),
        "landed by a commit of its own: {done}"
    );
    assert_eq!(lab.main_line("f.txt", 2), "two");
}

// 撤回说明里可以有任何字符（这里是 0x1e），不用 git 库读主干时也一样记下来。
#[test]
fn a_revert_message_may_hold_any_character() {
    let mut lab = Lab::new("revert-message");
    lab.env.push(("AIGIT_NO_LIB".to_string(), "1".to_string()));
    let c1 = land(&lab, "w1", 2, "two");
    lab.settle();
    let landing = landing_of(&lab, &c1);
    revert(
        &lab,
        json!({"landing": landing, "message": "left\u{1e}right"}),
    );
    run(&lab);
    assert_eq!(lab.main_line("f.txt", 2), "2");
    assert_eq!(lab.count("reverted", Some(&c1)), 1);
    assert_eq!(show(&lab, &c1)["landed"][0]["reverted"], lab.main());
}

// 落地之后、目录自己把改动关掉之前就要求撤回：目录因为“已落地”关改动时，不取消这条撤回。
#[test]
fn a_revert_asked_for_before_the_directory_ends_the_change_is_kept() {
    let lab = Lab::new("revert-before-sync");
    // Keep the change open until `sync` below (otherwise `catch_up` auto-closes it).
    lab.no_follow();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.quiet(&w, &["land", "--no-wait"]);
    run(&lab);
    let c1 = lab.change(&w);
    lab.hook("cat > /dev/null; exit 0");
    let r = revert(&lab, json!({"change": c1}));
    let synced = lab.quiet(&w, &["sync"]);
    assert_eq!(synced["closed"], "landed", "{synced}");
    let id = r["entry"].as_i64().unwrap();
    assert_eq!(lab.entry(id)["state"], "queued");
    run(&lab);
    assert_eq!(lab.entry(id)["state"], "landed");
    assert_eq!(lab.main_line("f.txt", 2), "2");
}

// 主干上已经有人用普通 git 提交把这次落地的内容改回去了，再要求撤回：照样记成撤回，改动重新打开。
#[test]
fn a_landing_undone_by_hand_is_taken_back_all_the_same() {
    let lab = Lab::new("revert-by-hand");
    let c1 = land(&lab, "w1", 2, "two");
    lab.settle();
    let landing = landing_of(&lab, &c1);
    let repo = lab.repo();
    lab.set_line(&repo, "f.txt", 2, "2");
    lab.git(&repo, &["commit", "-q", "-am", "by hand"]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.main_line("f.txt", 2), "2");
    let r = revert(&lab, json!({"landing": landing}));
    run(&lab);
    let done = lab.entry(r["entry"].as_i64().unwrap());
    assert_eq!(done["state"], "landed", "{done}");
    let shown = show(&lab, &c1);
    assert_eq!(shown["landed"][0]["reverted"], lab.main(), "{shown}");
    assert_eq!(shown["change"]["close_reason"], "reverted");
    assert_eq!(lab.count("reverted", Some(&c1)), 1);
}

// 撤回在等 hook 批的时候：
// 1) 在 main 分支手写 Aigit-Revert trailer 的普通 git 提交会被统一的 advance 规则拒收（landing_outside）；
// 2) 主干直接出现带该撤回标记的提交后，核对主干时等待中的撤回算落了。
#[test]
fn a_waiting_revert_done_by_hand_is_settled() {
    let lab = Lab::new("revert-waiting-by-hand");
    let c1 = land(&lab, "w1", 2, "two");
    lab.settle();
    let landing = landing_of(&lab, &c1);
    lab.hook("cat > /dev/null\necho '{\"decision\":\"pending\",\"reason\":\"later\"}'");
    let r = revert(&lab, json!({"landing": landing}));
    run(&lab);
    let id = r["entry"].as_i64().unwrap();
    assert_eq!(lab.entry(id)["state"], "waiting");
    let repo = lab.repo();
    lab.set_line(&repo, "f.txt", 2, "2");
    let message = format!("undo\n\nAigit-Revert: {landing}");
    lab.git(&repo, &["commit", "-q", "-am", &message]);
    let hand_commit = lab.branch_main();

    // Forged Aigit-Revert trailer on `refs/heads/main` is rejected by unified `take_in` -> `advance`.
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.entry(id)["state"], "waiting");
    assert_eq!(lab.count("reverted", Some(&c1)), 0);
    let st = lab.quiet(&repo, &["status"]);
    assert_eq!(st["mirror"]["state"], "apart", "{st}");

    // Directly moving `refs/aigit/main` to `hand_commit` and reconciling settles the waiting revert.
    lab.git(&repo, &["update-ref", MAIN, &hand_commit]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.entry(id)["state"], "landed");
    assert_eq!(lab.count("reverted", Some(&c1)), 1);
}

// 落地是主干上的根提交（没有父提交）：撤回它就是把它带来的都拿掉。
#[test]
fn a_landing_with_no_parent_can_be_taken_back() {
    let lab = Lab::new("revert-root");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.quiet(&w, &["publish"]);
    let c1 = lab.change(&w);
    let v = lab.request(json!({"op": "changes", "ids": [c1]}));
    let version = v.json["changes"][0]["latest"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let repo = lab.repo();
    let tree = lab.git(&repo, &["rev-parse", &format!("{version}^{{tree}}")]);
    let message = format!("root\n\nAigit-Change: {c1}\nAigit-Version: {version}\n");
    let root = lab.git(&repo, &["commit-tree", &tree, "-m", &message]);
    lab.git(&repo, &["update-ref", MAIN, &root]);
    lab.quiet(&repo, &["ls"]);
    let r = revert(&lab, json!({"landing": root}));
    run(&lab);
    let done = lab.entry(r["entry"].as_i64().unwrap());
    assert_eq!(done["state"], "landed", "{done}");
    assert_eq!(
        lab.git(&repo, &["ls-tree", MAIN]),
        "",
        "what it brought is gone"
    );
}

// 库回到了发布之前（版本和改动的记录都没了），落地还在主干上：照样能撤回，git 里有落地和它的父提交就够。
#[test]
fn a_landing_whose_version_record_is_lost_can_be_taken_back() {
    let lab = Lab::new("revert-no-record");
    let c1 = land(&lab, "w1", 2, "two");
    lab.settle();
    let landing = landing_of(&lab, &c1);
    delete_version_records(&lab);
    let r = revert(&lab, json!({"landing": landing}));
    run(&lab);
    let done = lab.entry(r["entry"].as_i64().unwrap());
    assert_eq!(done["state"], "landed", "{done}");
    assert_eq!(lab.main_line("f.txt", 2), "2");
}

// 没给撤回说明时，默认说明用被撤的那次落地提交自己的标题行，不用改动的自定义标题。
#[test]
fn a_revert_is_named_after_the_change() {
    let lab = Lab::new("revert-title");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.git(&w, &["add", "-A"]);
    let tree = lab.git(&w, &["write-tree"]);
    let base = lab.main();
    let change = "0123456789abcdef0123456789abcdef";
    let message = format!("genuine commit title\n\nAigit-Change: {change}\n");
    let repo = lab.repo();
    let version = lab.git(&repo, &["commit-tree", &tree, "-p", &base, "-m", &message]);
    let published = json!({"op": "publish", "change": change, "commit": version, "title": "explicit change title"});
    let r = lab.request(published);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let r = lab.request(json!({"op": "enqueue", "change": change, "version": version}));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    run(&lab);
    revert(&lab, json!({"change": change}));
    run(&lab);
    let subject = lab.git(&repo, &["log", "-1", "--format=%s", MAIN]);
    assert_eq!(subject, "撤回：genuine commit title");
}

// `aigit show` 文本输出和 `--json` 一致：未落地无标记，已落地标 [已落地]，撤回后标 [已撤回]，
// 同一版重新落地后再标 [已落地]。
#[test]
fn show_text_marks_reverted_landing_and_restores_landed_when_relanded() {
    let lab = Lab::new("revert-show-text");
    lab.no_follow();
    let repo = lab.repo();
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let pub_r = lab.ok(&w, &["publish"]);
    let change = lab.change(&w);
    let version = pub_r["published"].as_str().unwrap().to_string();

    let before = lab.text(&repo, &["show", &change]);
    assert!(
        !before.contains("[已落地]") && !before.contains("[已撤回]"),
        "before land: {before}"
    );

    assert!(common::landed(&lab.quiet(&w, &["land", "--no-wait"])));
    lab.settle();
    let after_land = lab.text(&repo, &["show", &change]);
    assert!(
        after_land.contains("[已落地]") && !after_land.contains("[已撤回]"),
        "after land: {after_land}"
    );

    revert(&lab, json!({"change": change}));
    run(&lab);
    let shown_json = lab.ok(&repo, &["show", &change]);
    assert!(
        shown_json["landed"][0]["reverted"].is_string(),
        "{shown_json}"
    );
    let after_revert = lab.text(&repo, &["show", &change]);
    assert!(
        after_revert.contains("[已撤回]") && !after_revert.contains("[已落地]"),
        "after revert: {after_revert}"
    );

    // Re-landing the same version restores `[已落地]`.
    let enq = lab.request(json!({"op": "enqueue", "change": change, "version": version}));
    assert_eq!(enq.code, 0, "{} {}", enq.out, enq.err);
    run(&lab);
    let after_reland = lab.text(&repo, &["show", &change]);
    assert!(
        after_reland.contains("[已落地]") && !after_reland.contains("[已撤回]"),
        "after reland: {after_reland}"
    );
}
