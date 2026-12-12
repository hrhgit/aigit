//! A fresh hook must let today's merge decide a previous refusal or noop.
use super::*;

fn changing_rules(empty: bool) {
    let scene = Scene::new("hook-rules", &["a", "b"]);
    scene.config("aigit.follow", "false");
    let attrs = scene.repo.join(".git/info/attributes");
    if empty {
        scene.config("merge.take-main.driver", "cat %B > %A");
        fs::write(&attrs, "f.txt merge=take-main\n").unwrap();
    }
    scene.session_start("a", "s");
    scene.prompt("a", "s");
    scene.edit("a", "s", "f.txt", "one\nmine\nthree\n");
    let version = scene.version("a");
    scene.write("b", "f.txt", "one\npeer\nthree\n");
    let peer = scene.aigit_quiet(&scene.dir("b"), &["land", "--no-wait"]);
    assert_eq!(peer["entry"]["state"], "landed", "{peer}");
    // Ask for the exact version. CLI land preflights the working copy
    // and can stop before a queue entry exists.
    let id = scene.status("a")["status"]["change"]["id"].clone();
    let mut cmd = std::process::Command::new(crate::common::bin_dir().join("aigit"));
    scene.env(&mut cmd);
    let mut child = cmd
        .current_dir(&scene.repo)
        .arg("request")
        .env("AIGIT_NO_RUNNER", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let req = json!({"protocol":2,"op":"enqueue","change":id,"version":version});
    crate::common::write_stdin(&mut child, req.to_string().as_bytes(), false);
    let out = child.wait_with_output().unwrap();
    let old: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(old["version"], version, "{old}");
    assert_eq!(
        old["state"],
        if empty { "noop" } else { "rejected" },
        "{old}"
    );
    if !empty {
        assert_eq!(old["reason"], "conflict", "{old}");
    }
    fs::write(&attrs, "f.txt merge=union\n").unwrap();
    let status = scene.status("a");
    assert_eq!(status["ok"], true, "{status}");
    let reply = scene.stop("a", "s", Some(0), false);
    scene.settle();
    let f = scene.on_main("f.txt").unwrap();
    assert!(
        f.contains("mine") && f.contains("peer"),
        "{f} {reply} {:?}",
        scene.queue()
    );
    let q = scene.queue();
    assert_eq!(q.len(), 3, "{q:?}");
    assert_eq!(q[0]["state"], "landed");
    assert_eq!(q[0]["version"], version);
    assert_eq!(q[1]["entry"], old["entry"]);
    assert!(Scene::said(&reply).is_empty(), "{reply}");
    assert!(!has_key_prefix(&scene.agent_status("a"), "land-failed:"));
}

#[test]
fn turn_end_rechecks_a_conflict_on_the_same_main() {
    changing_rules(false);
}

#[test]
fn turn_end_rechecks_a_noop_on_the_same_main() {
    changing_rules(true);
}
