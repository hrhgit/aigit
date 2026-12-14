use super::*;
use std::process::Child;
use std::thread;
use std::time::{Duration, Instant};

const LOCK: &str = "aigit-marketplace.lock";

fn finish(child: Child, installed: bool, changed: bool) {
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    let item = &value["items"][0];
    assert_eq!(item["installed"], installed, "{value}");
    assert_eq!(item["changed"], changed, "{value}");
}

fn competing_install(first_op: &str, pause_at: &str) {
    let mut lab = Sandbox::new();
    lab.git(&["init", "-q", "other"]);
    lab.git(&[
        "-C",
        "other",
        "config",
        "--local",
        "aigit-agent.host.codex.path",
        lab.program.to_str().unwrap(),
    ]);
    let removing = first_op == "remove";
    if removing {
        lab.call("install", true, true);
    }
    let gate = lab.root.path().join(format!("pause-{pause_at}"));
    fs::write(&gate, "").unwrap();
    let mut first = lab.start(&format!("{}\n", lab.request(first_op)));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !lab.root.path().join("paused").exists() {
        assert!(first.try_wait().unwrap().is_none());
        assert!(Instant::now() < deadline, "native step did not pause");
        thread::sleep(Duration::from_millis(5));
    }
    lab.repo = lab.root.path().join("other");
    let mut second = lab.start(&format!("{}\n", lab.request("install")));
    let reads: Vec<_> = ["plan", "check", "remove_plan"]
        .map(|op| lab.start(&format!("{}\n", lab.request(op))))
        .into_iter()
        .map(|child| child.wait_with_output().unwrap())
        .collect();
    let premature = second.try_wait().unwrap();
    fs::remove_file(gate).unwrap();
    finish(first, !removing, true);
    finish(second, true, removing);
    assert!(
        premature.is_none(),
        "second writer did not wait for the first"
    );
    for out in reads {
        assert!(!out.status.success(), "{out:?}");
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            value["message"].as_str().unwrap().contains("正在装卸"),
            "{value}"
        );
        assert_eq!(value["items"], json!([]));
    }
    lab.call("check", true, false);
    lab.verify_hooks();
    assert_eq!(lab.calls(), if removing { 6 } else { 2 });
}

#[test]
fn another_repository_waits_for_an_incomplete_cache() {
    competing_install("install", "add");
}

#[test]
fn another_repository_cannot_accept_a_package_being_removed() {
    competing_install("remove", "remove");
}

#[test]
fn reads_share_the_existing_lock_without_modifying_it() {
    let lab = Sandbox::new();
    fs::create_dir(&lab.home).unwrap();
    let path = lab.home.join(LOCK);
    fs::write(&path, "sentinel").unwrap();
    let file = fs::File::open(&path).unwrap();
    file.lock_shared().unwrap();
    let before = platform::file_stamp(&path).unwrap();
    lab.call("plan", false, true);
    lab.call("check", false, false);
    lab.call("remove_plan", false, false);
    assert_eq!(platform::file_stamp(&path).unwrap(), before);
    assert_eq!(fs::read_to_string(path).unwrap(), "sentinel");
    assert_eq!(lab.calls(), 0);
}

#[test]
fn invalid_lock_paths_are_rejected_even_in_preview() {
    let lab = Sandbox::new();
    fs::create_dir(&lab.home).unwrap();
    let lock = lab.home.join(LOCK);
    let private = lab.root.path().join("private");
    fs::write(&private, "untouched").unwrap();
    symlink(&private, &lock).unwrap();
    for op in ["plan", "check", "remove_plan", "remove", "install"] {
        lab.reject(op);
    }
    assert_eq!(fs::read_to_string(private).unwrap(), "untouched");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    for op in ["plan", "check", "remove_plan", "remove", "install"] {
        lab.reject(op);
    }
    assert!(lock.is_dir());
    assert_eq!(lab.calls(), 0);
}
