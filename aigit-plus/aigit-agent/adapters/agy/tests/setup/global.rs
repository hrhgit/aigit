//! Global-scope setup, recovery, tamper refusal, and lock concurrency tests.

use super::{Sandbox, assert_rendered_hooks};
use serde_json::json;
use std::fs;
use std::os::unix::fs::symlink;
use std::time::{Duration, Instant};

fn wait_for(path: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn global_lifecycle_is_readonly_when_absent_and_verifies_rendered_package() {
    let lab = Sandbox::new();
    let dir = lab.repo.as_path();

    for (op, want_changed) in [
        ("plan", true),
        ("check", false),
        ("remove_plan", false),
        ("remove", false),
    ] {
        let res = lab.send(&lab.request(op, "global", &[dir]), true);
        assert_eq!(res["items"][0]["installed"], false, "{op}: {res}");
        assert_eq!(res["items"][0]["changed"], want_changed, "{op}: {res}");
    }
    assert!(!lab.root.path().join(".gemini").exists());
    assert!(lab.calls().is_empty());

    let ins = lab.send(&lab.request("install", "global", &[dir]), true);
    assert_eq!(ins["items"][0]["installed"], true, "{ins}");
    assert_eq!(ins["items"][0]["changed"], true, "{ins}");
    assert_rendered_hooks(&lab.global_dir().join("hooks.json"), &lab.program);

    let chk = lab.send(&lab.request("check", "global", &[dir]), true);
    assert_eq!(chk["items"][0]["installed"], true, "{chk}");
    assert_eq!(chk["items"][0]["changed"], false, "{chk}");

    let rerun = lab.send(&lab.request("install", "global", &[dir]), true);
    assert_eq!(rerun["items"][0]["installed"], true, "{rerun}");
    assert_eq!(rerun["items"][0]["changed"], false, "{rerun}");

    // Project scope sees the verified global install and skips local copy.
    let proj = lab.send(&lab.request("plan", "project", &[dir]), true);
    assert_eq!(proj["items"][0]["installed"], true, "{proj}");
    assert_eq!(proj["items"][0]["changed"], false, "{proj}");
    assert!(!lab.project_dir(dir).exists());

    let rm = lab.send(&lab.request("remove", "global", &[dir]), true);
    assert_eq!(rm["items"][0]["installed"], false, "{rm}");
    assert_eq!(rm["items"][0]["changed"], true, "{rm}");
    assert!(!lab.global_dir().exists());
}

#[test]
fn global_refuses_disabled_foreign_tampered_extra_and_symlink_states() {
    let lab = Sandbox::new();
    let dir = lab.repo.as_path();
    let gdir = lab.global_dir();

    // 1. Install cleanly, then mark disabled in `agy plugin list`.
    lab.send(&lab.request("install", "global", &[dir]), true);
    let list_override = lab.root.path().join("agy-list.json");
    fs::write(
        &list_override,
        r#"[{"name":"aigit-agent","enabled":false}]"#,
    )
    .unwrap();
    let dis = lab.send(&lab.request("plan", "global", &[dir]), false);
    assert!(dis["message"].as_str().unwrap().contains("停用"), "{dis}");
    fs::remove_file(&list_override).unwrap();

    // 2. Extra unexpected user file in global dir is refused and preserved.
    let extra = gdir.join("user-extra.txt");
    fs::write(&extra, "keep\n").unwrap();
    let err = lab.send(&lab.request("remove", "global", &[dir]), false);
    assert!(
        err["message"].as_str().unwrap().contains("额外文件"),
        "{err}"
    );
    assert_eq!(fs::read_to_string(&extra).unwrap(), "keep\n");
    fs::remove_file(&extra).unwrap();

    // 3. Tampered file inside global dir is refused and not deleted.
    fs::write(gdir.join("README.md"), "user edited\n").unwrap();
    let err = lab.send(&lab.request("install", "global", &[dir]), false);
    assert!(err["message"].as_str().unwrap().contains("不符"), "{err}");
    assert_eq!(
        fs::read_to_string(gdir.join("README.md")).unwrap(),
        "user edited\n"
    );
    fs::remove_dir_all(&gdir).unwrap();

    // 4. Symlinked global plugin dir is refused.
    let outside = lab.root.path().join("outside-global");
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, &gdir).unwrap();
    let err = lab.send(&lab.request("plan", "global", &[dir]), false);
    assert!(err["message"].as_str().unwrap().contains("软链接"), "{err}");
    assert!(outside.is_dir());
}

#[test]
fn global_recovers_interrupted_install_and_partial_states() {
    let lab = Sandbox::new();
    let dir = lab.repo.as_path();
    let gdir = lab.global_dir();
    let list_override = lab.root.path().join("agy-list.json");

    // 1. Interrupted install fails cleanly without claiming installed.
    fs::write(lab.root.path().join("fail-install"), b"").unwrap();
    lab.send(&lab.request("install", "global", &[dir]), false);
    fs::remove_file(lab.root.path().join("fail-install")).unwrap();
    assert!(!gdir.exists());

    // 2. Partial state A: listed as enabled, but plugin dir missing on disk.
    fs::create_dir_all(gdir.parent().unwrap()).unwrap();
    fs::write(&list_override, r#"[{"name":"aigit-agent","enabled":true}]"#).unwrap();
    let chk = lab.send(&lab.request("check", "global", &[dir]), true);
    assert_eq!(chk["items"][0]["installed"], false, "{chk}");
    let rm_partial = lab.send(&lab.request("remove", "global", &[dir]), true);
    assert_eq!(rm_partial["items"][0]["installed"], false, "{rm_partial}");
    let _ = fs::remove_file(&list_override);

    // 3. Partial state B: valid rendered files on disk, but missing from `agy plugin list`.
    lab.send(&lab.request("install", "global", &[dir]), true);
    fs::write(&list_override, "[]").unwrap();
    let plan = lab.send(&lab.request("plan", "global", &[dir]), true);
    assert_eq!(plan["items"][0]["installed"], false, "{plan}");
    assert_eq!(plan["items"][0]["changed"], true, "{plan}");
    fs::remove_file(&list_override).unwrap();

    // Re-install restores complete verified state.
    let fixed = lab.send(&lab.request("install", "global", &[dir]), true);
    assert_eq!(fixed["items"][0]["installed"], true, "{fixed}");
}

#[test]
fn global_lock_serializes_concurrent_install_and_reports_busy_on_timeout() {
    let lab = Sandbox::new();
    let dir = lab.repo.as_path();
    let pause = lab.root.path().join("pause-install");
    let paused = lab.root.path().join("paused");
    fs::write(&pause, b"").unwrap();

    let req = format!("{}\n", lab.request("install", "global", &[dir]));
    let first = lab.start(&req);
    wait_for(&paused);

    // Second concurrent writer hits the 2s global lock timeout and fails cleanly without touching files.
    let second = lab.send(&lab.request("install", "global", &[dir]), false);
    assert!(
        second["message"].as_str().unwrap().contains("正在装卸"),
        "{second}"
    );

    // Release first writer; it completes cleanly.
    fs::remove_file(&pause).unwrap();
    let out = first.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["ok"], true, "{val}");
    assert_eq!(val["items"][0]["installed"], true, "{val}");
    assert_eq!(val["scopes"], json!(["project", "global"]));
}
