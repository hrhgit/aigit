use crate::common::{self, Cluster, Machine};
use aigit_plugin_kit::fsutil::probe_lock_busy;
use aigit_plugin_kit::platform;
use aigit_plugin_kit::testing::{
    WAIT_LIMIT, run_lock_owner, spawn_run_lock_owner, wait_for, wait_until, wait_until_ok,
};
use serde_json::Value;
use std::fs;
use std::time::Duration;

const EXIT_LIMIT: Duration = Duration::from_secs(5);

#[test]
fn owner_process() {
    run_lock_owner(common::aigit_bin, &["multi", "start"]);
}

fn fixture(name: &str) -> Cluster {
    let cluster = Cluster::new(name, &["alpha"]);
    let machine = &cluster.machines[0];
    machine.install_origin();
    machine.config("aigit-multi.idleExit", "0");
    cluster
}

fn pid(started: &Value) -> u32 {
    assert_eq!(started["started"], true, "{started}");
    started["pid"].as_u64().unwrap().try_into().unwrap()
}

// The process table isn't implemented on Windows. On Linux also verify that the
// direct child is the persistent request stream by inspecting its arguments.
fn stream_pid(daemon: u32) -> Option<u32> {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return None;
    }
    Some(wait_until_ok("daemon's request stream", WAIT_LIMIT, || {
        let table = platform::read_process_table().map_err(|e| e.description())?;
        table
            .procs
            .iter()
            .filter(|p| p.ppid == daemon)
            .find(|p| {
                p.exe.as_deref().and_then(|path| path.file_name()) == Some("aigit".as_ref())
                    && (!cfg!(target_os = "linux")
                        || fs::read(format!("/proc/{}/cmdline", p.pid))
                            .is_ok_and(|cmd| cmd.split(|b| *b == 0).any(|arg| arg == b"--stream")))
            })
            .map(|p| p.pid)
            .ok_or("no aigit request --stream child")
    }))
}

fn wait_exited(cluster: &Cluster, daemon: u32, stream: Option<u32>) {
    let roots = cluster.all_roots();
    let locks = cluster.all_multi_locks();
    wait_until_ok("daemon and request stream exit", EXIT_LIMIT, || {
        if platform::is_process_alive(daemon) {
            return Err(format!("daemon {daemon} is still alive"));
        }
        if let Some(pid) = stream
            && (platform::is_process_alive(pid)
                || (cfg!(target_os = "linux")
                    && std::path::Path::new(&format!("/proc/{pid}")).exists()))
        {
            return Err(format!("stream {pid} has not been reaped"));
        }
        let residual = common::residual_cluster_processes(&roots, &locks);
        if residual.is_empty() {
            Ok(())
        } else {
            Err(format!("leftover processes or locks: {residual:?}"))
        }
    });
}

fn wait_offline(machine: &Machine, daemon: u32) {
    wait_for("same daemon reports remote offline", || {
        let status = machine.status_json();
        assert!(platform::is_process_alive(daemon));
        status["last_round"]["error_code"] == "offline" && status["offline_since"].is_number()
    });
}

fn recover_remote(cluster: &Cluster, machine: &Machine, daemon: u32) {
    let new_main = machine.manual_commit_on_main("recovered.txt", "after offline\n", "recovered");
    fs::rename(cluster.root.join("offline.git"), &cluster.remote).unwrap();
    wait_for("same daemon pushes new main after remote recovery", || {
        assert!(platform::is_process_alive(daemon));
        cluster.remote_refs().get("refs/heads/main") == Some(&new_main)
            && machine.status_json()["offline_since"].is_null()
    });
}

#[test]
fn killed_owner_releases_lock_and_stops_daemon() {
    kill_owner(false);
}

#[test]
fn killed_owner_stops_offline_daemon_after_successful_recovery() {
    kill_owner(true);
}

fn kill_owner(offline: bool) {
    let cluster = fixture(if offline {
        "run-lock-offline"
    } else {
        "run-lock-kill"
    });
    let machine = &cluster.machines[0];
    let (mut owner, lock, started) =
        spawn_run_lock_owner(&machine.inner, "run_lock::owner_process");
    let daemon = pid(&started);
    assert!(probe_lock_busy(&lock).unwrap());

    if offline {
        let missing = cluster.root.join("offline.git");
        fs::rename(&cluster.remote, &missing).unwrap();
        wait_offline(machine, daemon);
        recover_remote(&cluster, machine, daemon);
        fs::rename(&cluster.remote, &missing).unwrap();
        wait_offline(machine, daemon);
    }

    let stream = stream_pid(daemon);
    assert!(platform::is_process_alive(daemon));
    assert!(stream.is_none_or(platform::is_process_alive));
    owner.kill().unwrap();
    assert!(!owner.wait().unwrap().success());
    wait_until("owner lock released", EXIT_LIMIT, || {
        !probe_lock_busy(&lock).unwrap()
    });
    assert!(lock.is_file(), "the owner was killed without running Drop");
    wait_exited(&cluster, daemon, stream);
}

#[test]
fn deleted_run_lock_stops_daemon() {
    let cluster = fixture("run-lock-delete");
    let machine = &cluster.machines[0];
    let daemon = pid(&machine.start_sync());
    let stream = stream_pid(daemon);
    let lock = machine.inner.run_lock_path();
    assert!(probe_lock_busy(lock).unwrap());
    fs::remove_file(lock).unwrap();
    wait_exited(&cluster, daemon, stream);
}

#[test]
fn daemon_without_run_lock_keeps_syncing() {
    let cluster = fixture("run-lock-unset");
    let machine = &cluster.machines[0];
    let out = machine
        .inner
        .command(&machine.inner.aigit, machine.repo())
        .args(["--json", "multi", "start"])
        .env_remove(aigit_plugin_kit::run_lock::ENV)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let daemon = pid(&serde_json::from_slice(&out.stdout).unwrap());
    fs::remove_file(machine.inner.run_lock_path()).unwrap();
    fs::rename(&cluster.remote, cluster.root.join("offline.git")).unwrap();
    wait_offline(machine, daemon);
    recover_remote(&cluster, machine, daemon);
    assert!(platform::is_process_alive(daemon));
}
