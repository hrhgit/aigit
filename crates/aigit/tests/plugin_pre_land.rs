//! Pre-land plugins: `hooks/pre-land` and programs named in `aigit.preLand`
//! (docs/core/plugins.md; docs/core/acceptance.md #63-#66, #103).
mod common;
use common::*;
use serde_json::Value;
use std::path::PathBuf;

const ASK: &str = "aigit.preLand";

/// A work directory with one line changed.
fn work(lab: &Lab, name: &str, line: usize) -> PathBuf {
    let dir = lab.connect(name);
    lab.set_line(&dir, "f.txt", line, name);
    dir
}

/// A lab in which nothing is started in the background: the test runs the
/// queue itself.
fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

/// A file of the lab that the scripts write to.
fn log(lab: &Lab, file: &str) -> String {
    lab.read(&lab.root, file)
}

/// A line of a script: append a word to a file of the lab.
fn note(lab: &Lab, file: &str, word: &str) -> String {
    format!("echo {word} >> '{}'", lab.root.join(file).display())
}

fn said(entry: &Value) -> &str {
    entry["detail"]["message"].as_str().unwrap_or("")
}

// 63. 落地前要问的程序可以有好几个：hooks/pre-land，再加配置 aigit.preLand 里的每个名字，
//     按顺序问，都放行才落地。
#[test]
fn every_program_named_is_asked_before_a_landing() {
    let lab = Lab::new("asked");
    lab.hook(&note(&lab, "asked", "file"));
    for name in ["one", "two"] {
        // Told the point as its first argument, and handed the candidate.
        let checks = "[ \"$1\" = pre-land ] || exit 9\ngrep -q '\"candidate\"' || exit 8\n[ -x \"$AIGIT_EXE\" ] || exit 7";
        lab.plugin(name, &format!("{}\n{checks}", note(&lab, "asked", name)));
        lab.name_plugin(ASK, name);
    }
    lab.name_plugin(ASK, "one"); // written twice, asked once
    let dir = work(&lab, "a", 2);
    let landed = lab.ok(&dir, &["land"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
    assert_eq!(log(&lab, "asked"), "file\none\ntwo\n");
    assert_eq!(lab.main_line("f.txt", 2), "a");
}

// 64. 第一个不放行的程序结束这次询问：后面的不问，原因里写明是哪个程序。
#[test]
fn the_first_program_to_refuse_ends_the_asking() {
    let lab = Lab::new("refuse");
    let no = format!(
        "{}\necho not like this >&2\nexit 1",
        note(&lab, "asked", "one")
    );
    lab.plugin("one", &no);
    lab.plugin("two", &note(&lab, "asked", "two"));
    lab.name_plugin(ASK, "one");
    lab.name_plugin(ASK, "two");
    let dir = work(&lab, "a", 2);
    let before = lab.main();
    let refused = lab.run(&dir, &["land"], &[], None);
    let entry = &refused.json["data"]["entry"];
    assert_eq!(
        entry["state"], "rejected",
        "{} {}",
        refused.out, refused.err
    );
    assert_eq!(entry["detail"]["by"], "one");
    assert!(said(entry).contains("aigit-one"), "{entry}");
    assert!(said(entry).contains("not like this"), "{entry}");
    assert_eq!(log(&lab, "asked"), "one\n");
    assert_eq!(lab.main(), before);
}

// What the file in `hooks/` says is passed on as it always was: no name put before it.
#[test]
fn the_file_in_hooks_refuses_in_its_own_words() {
    let lab = Lab::new("file");
    lab.hook("echo no >&2\nexit 1");
    lab.plugin("after", &note(&lab, "asked", "after"));
    lab.name_plugin(ASK, "after");
    let dir = work(&lab, "a", 2);
    let refused = lab.run(&dir, &["land"], &[], None);
    let entry = &refused.json["data"]["entry"];
    assert_eq!(
        entry["state"], "rejected",
        "{} {}",
        refused.out, refused.err
    );
    assert_eq!(said(entry), "no");
    assert!(entry["detail"]["by"].is_null(), "{entry}");
    assert_eq!(log(&lab, "asked"), "");
}

// 65. 一个程序说“还要等”：请求停在一边，写明是谁；重问时从头把每个程序再问一遍。
#[test]
fn a_program_that_says_wait_is_asked_again_and_so_are_the_others() {
    let lab = quiet_lab("wait");
    lab.plugin("one", &note(&lab, "asked", "one"));
    let waited = lab.root.join("waited");
    let wait = format!(
        "{}\nif [ ! -e '{w}' ]; then : > '{w}'; echo '{{\"decision\":\"pending\",\"reason\":\"not yet\"}}'; fi",
        note(&lab, "asked", "two"),
        w = waited.display()
    );
    lab.plugin("two", &wait);
    lab.name_plugin(ASK, "one");
    lab.name_plugin(ASK, "two");
    let dir = work(&lab, "a", 2);
    let id = lab.ok(&dir, &["land", "--no-wait"])["entry"]["entry"]
        .as_i64()
        .unwrap();
    lab.ok(&lab.repo(), &["queue", "run"]);
    let entry = lab.entry(id);
    assert_eq!(entry["state"], "waiting", "{entry}");
    assert_eq!(entry["detail"]["by"], "two");
    assert!(
        said(&entry).contains("aigit-two") && said(&entry).contains("not yet"),
        "{entry}"
    );
    let waiting = lab.events().into_iter().find(|e| e["kind"] == "waiting");
    assert_eq!(waiting.unwrap()["data"]["by"], "two");

    lab.ok(&lab.repo(), &["queue", "retry", &id.to_string()]);
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id)["state"], "landed");
    assert_eq!(log(&lab, "asked"), "one\ntwo\none\ntwo\n");
}

// 103. 等着的请求，它的版本被别人用别的办法放进了主干（提交说明里写着是哪个改动的哪个版本）：
//      请求记成已落地，不再等，也不再落一次。
#[test]
fn a_waiting_request_brought_into_main_by_someone_else_is_landed() {
    let lab = quiet_lab("wait-elsewhere");
    lab.plugin(
        "slow",
        r#"echo '{"decision":"pending","reason":"not yet"}'"#,
    );
    lab.name_plugin(ASK, "slow");
    let dir = work(&lab, "a", 2);
    let entry = lab.ok(&dir, &["land", "--no-wait"])["entry"].clone();
    let id = entry["entry"].as_i64().unwrap();
    lab.ok(&lab.repo(), &["queue", "run"]);
    assert_eq!(lab.entry(id)["state"], "waiting");

    let (change, version) = (
        entry["change"].as_str().unwrap(),
        entry["version"].as_str().unwrap(),
    );
    let (repo, main) = (lab.repo(), lab.main());
    let tree = lab.git(&repo, &["rev-parse", &format!("{version}^{{tree}}")]);
    let message = format!("by hand\n\nAigit-Change: {change}\nAigit-Version: {version}\n");
    let made = lab.git(&repo, &["commit-tree", &tree, "-p", &main, "-m", &message]);
    lab.git(&repo, &["update-ref", MAIN, &made, &main]);

    lab.ok(&repo, &["queue", "run"]);
    let after = lab.entry(id);
    assert_eq!(after["state"], "landed", "{after}");
    assert_eq!(lab.main(), made, "not landed a second time");
    let landed: Vec<Value> = lab
        .events()
        .into_iter()
        .filter(|e| e["kind"] == "landed")
        .collect();
    assert_eq!(landed.len(), 1, "{landed:?}");
    assert_eq!(landed[0]["data"]["main"], made.as_str());
}

// 66. 登记了名字却找不到程序、名字不是一个普通的词：不放行，说明原因。不会当成没人要问。
#[test]
fn a_program_that_is_named_and_cannot_be_run_refuses() {
    let lab = Lab::new("ghost");
    lab.name_plugin(ASK, "ghost");
    let dir = work(&lab, "a", 2);
    let before = lab.main();
    let refused = lab.run(&dir, &["land"], &[], None);
    let entry = &refused.json["data"]["entry"];
    assert_eq!(
        entry["state"], "rejected",
        "{} {}",
        refused.out, refused.err
    );
    assert_eq!(entry["detail"]["by"], "ghost");
    assert!(said(entry).contains("aigit-ghost"), "{entry}");

    // A name that is no plain word is not looked for as a program at all.
    lab.git(&lab.repo(), &["config", ASK, "../sneaky"]);
    let refused = lab.run(&dir, &["land"], &[], None);
    let entry = &refused.json["data"]["entry"];
    assert_eq!(
        entry["state"], "rejected",
        "{} {}",
        refused.out, refused.err
    );
    assert!(said(entry).contains("不能用"), "{entry}");
    assert_eq!(lab.main(), before);
}
