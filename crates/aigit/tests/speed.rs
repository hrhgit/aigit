//! How many gits the commands an agent's hook runs at every step start.
mod common;

use common::Lab;
use std::fs;
use std::path::Path;

/// The git commands (the word after git's own options) that `aigit <args>`
/// started in `dir`, in the order they started.
fn started(lab: &Lab, dir: &Path, name: &str, args: &[&str]) -> Vec<String> {
    let trace = lab.root.join(name);
    fs::create_dir_all(&trace).unwrap();
    let traced = [("GIT_TRACE2_EVENT", trace.to_str().unwrap())];
    let r = lab.run(dir, args, &traced, None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let mut gits = vec![];
    for file in fs::read_dir(&trace).unwrap() {
        for line in fs::read_to_string(file.unwrap().path()).unwrap().lines() {
            let event: serde_json::Value = serde_json::from_str(line).unwrap();
            if event["event"] != "start" {
                continue;
            }
            let argv: Vec<&str> = event["argv"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap())
                .collect();
            // `git -C <dir> --literal-pathspecs add …`: the first word that
            // is not an option of git's own or the value of `-C`.
            let mut words = argv.iter().skip(1);
            while let Some(word) = words.next() {
                if *word == "-C" || *word == "-c" {
                    words.next();
                } else if !word.starts_with('-') {
                    gits.push((
                        event["time"].as_str().unwrap().to_string(),
                        word.to_string(),
                    ));
                    break;
                }
            }
        }
    }
    gits.sort();
    gits.into_iter().map(|(_, git)| git).collect()
}

// 改了一个文件之后的 publish 只起读文件、写索引的那一个 git（`git add`）：索引的树
// 在进程里写；新版本的引用在进程里建，aigit 自己装的 reference-transaction hook
// 说明了它只看分支，不用为它交给 git。
#[test]
fn publishing_one_file_starts_only_the_gits_that_read_it() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return; // without the library every ref is made by a git
    }
    let lab = Lab::new("speed-publish");
    let w = lab.connect("w1");
    let hook = lab.repo().join(".git/hooks/reference-transaction");
    let installed = fs::read_to_string(&hook).unwrap_or_default();
    assert!(installed.contains("only refs/heads/"), "{installed}");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish", "--path", "f.txt"]);
    lab.set_line(&w, "f.txt", 3, "three");
    let gits = started(&lab, &w, "trace-publish", &["publish", "--path", "f.txt"]);
    assert_eq!(gits, ["add"]);
    // Looking starts none.
    let gits = started(&lab, &w, "trace-status", &["status"]);
    assert!(gits.is_empty(), "{gits:?}");
}

// publish、status 的回答里带着 HEAD 在哪个提交：插件用不着再起一个 git 去问。
#[test]
fn a_report_says_where_head_is() {
    let lab = Lab::new("speed-head");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let head = lab.git(&w, &["rev-parse", "HEAD"]);
    let r = lab.ok(&w, &["publish"]);
    assert_eq!(r["head"], head.trim());
    lab.git(&w, &["commit", "-qam", "two"]);
    let head = lab.git(&w, &["rev-parse", "HEAD"]);
    assert_eq!(lab.ok(&w, &["status"])["head"], head.trim());
}

// publish 复用内核返回的 status 时，不带出仅属 publish 请求的 `added` 字段，与 `status` 一致。
#[test]
fn publish_reused_status_matches_status_shape() {
    let lab = Lab::new("speed-status-reuse");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let pub1 = lab.ok(&w, &["publish"]);
    assert!(pub1["status"].get("added").is_none(), "{pub1}");
    let st1 = lab.ok(&w, &["status"]);
    assert_eq!(pub1["status"], st1["status"]);

    // Unchanged publish reuses center_state's status too.
    let pub2 = lab.ok(&w, &["publish", "--path", "f.txt"]);
    assert!(pub2["published"].is_null(), "{pub2}");
    assert!(pub2["status"].get("added").is_none(), "{pub2}");
    assert_eq!(pub2["status"], st1["status"]);
}
