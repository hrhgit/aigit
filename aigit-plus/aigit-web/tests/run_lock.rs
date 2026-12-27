use crate::common;
use crate::common::Lab;
use aigit_plugin_kit::fsutil::probe_lock_busy;
use aigit_plugin_kit::platform::is_process_alive;
use aigit_plugin_kit::testing::{run_lock_owner, spawn_run_lock_owner, wait_until};
use std::time::Duration;

#[test]
fn owner_process() {
    run_lock_owner(common::aigit_bin, &["web", "start"]);
}

#[test]
fn killed_owner_stops_background_web_service() {
    let lab = Lab::new("run-lock-kill");
    let (mut owner, lock, started) = spawn_run_lock_owner(&lab, "run_lock::owner_process");
    assert_eq!(started["started"], true, "{started}");
    let pid: u32 = started["pid"].as_u64().unwrap().try_into().unwrap();
    let dir = lab.data_dir().join("web");
    let server_lock = dir.join("server.lock");
    assert!(probe_lock_busy(&lock).unwrap());
    assert!(probe_lock_busy(&server_lock).unwrap());
    assert!(is_process_alive(pid));

    owner.kill().unwrap();
    assert!(!owner.wait().unwrap().success());
    wait_until(
        "web service stops and releases its lock",
        Duration::from_secs(5),
        || {
            !probe_lock_busy(&lock).unwrap()
                && !probe_lock_busy(&server_lock).unwrap()
                && !dir.join("server.json").exists()
                && !is_process_alive(pid)
        },
    );
    assert!(lock.is_file(), "the owner was killed without running Drop");
}
