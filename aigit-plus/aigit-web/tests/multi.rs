//! 页面总览从真实多机插件的只读状态列出空闲运行机和最后一次同步位置。
use crate::common::{Lab, get, get_json};
use std::path::Path;

struct Synced<'a>(&'a Lab, Vec<&'a Path>);
impl Drop for Synced<'_> {
    fn drop(&mut self) {
        for dir in &self.1 {
            let _ = self.0.aigit_raw(dir, &["multi", "uninstall"], &[], None);
        }
    }
}

#[test]
fn web_shows_both_centers_even_when_they_have_no_workdirs() {
    let lab = Lab::new("shared-dashboard");
    lab.real_plugin("aigit-multi", "aigit-multi");
    lab.real_plugin("aigit-versions", "aigit-versions");
    lab.real_plugin("aigit-test", "aigit-test");
    lab.real_plugin("aigit-run", "aigit-run");
    let repo = lab.repo();
    let bare = lab.root.join("shared.git");
    let ci = lab.root.join("ci");
    lab.git(
        &repo,
        &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
    );
    lab.git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    let _guard = Synced(&lab, vec![&repo, &ci]);
    lab.aigit(&repo, &["multi", "install", "origin"]);
    lab.aigit(&repo, &["multi", "stop"]);
    lab.git(
        &repo,
        &["clone", "-q", bare.to_str().unwrap(), ci.to_str().unwrap()],
    );
    lab.git(&ci, &["config", "aigit.machineName", "builder"]);
    lab.aigit(&ci, &["init"]);
    lab.aigit(&ci, &["multi", "install", "origin"]);
    lab.aigit(&ci, &["multi", "stop"]);
    let id = lab.aigit(&ci, &["multi", "status"])["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["self"] == true)
        .unwrap()["machine"]
        .as_str()
        .unwrap()
        .to_string();
    for (dir, runner) in [(&ci, "self"), (&repo, &id)] {
        lab.git(dir, &["config", "aigit-test.cmd", "exit 0"]);
        lab.aigit(dir, &["test", "install", "--runner", runner]);
    }
    lab.aigit(&ci, &["test", "run"]);
    lab.aigit(&ci, &["multi", "run", "--once"]);
    lab.aigit(&repo, &["multi", "run", "--once"]);
    let addr = lab.start();
    let v = get_json(addr, "/api/state");
    assert_eq!(v["machines"].as_array().unwrap().len(), 2, "{v}");
    assert_eq!(v["machines"][1]["name"], "builder", "{v}");
    assert_eq!(v["machines"][1]["dirs"], serde_json::json!([]));
    assert_eq!(v["machines"][1]["sync"]["facts"][0], "test");
    assert_eq!(v["machines"][1]["sync"]["main"], lab.main_commit());
    assert_eq!(v["sync"]["paused"], true);
    assert_eq!(v["main"]["tests"]["state"], "pass");
    assert_eq!(v["main"]["tests"]["shared"]["runner"], id);
    let (_, js) = get(addr, "/app.js");
    assert!(js.contains("machineSummary"));
    lab.web(&["stop"]);
}
