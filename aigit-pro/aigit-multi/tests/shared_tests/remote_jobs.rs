use super::{Cluster, Machine, Value, call, common, install};

fn wait_status(client: &Machine, runner: &Machine, id: &str, want: &str) -> Value {
    common::wait_for("跨机测试状态", || {
        runner.run_once_ok();
        client.run_once_ok();
        call(client, &["test", "status", id], 0)["state"] == want
    });
    call(client, &["test", "status", id], 0)
}

#[test]
fn remote_retest_survives_duplicate_delivery_and_keeps_the_shared_result() {
    let cluster = Cluster::new("remote-test", &["runner", "client"]);
    let (runner, client) = (&cluster.machines[0], &cluster.machines[1]);
    install(&cluster);
    let marker = cluster.root.join("once");
    for m in [runner, client] {
        m.config(
            "aigit-test.cmd",
            &format!("echo pass >> '{}'", marker.display()),
        );
    }
    runner.run_once_ok();
    client.run_once_ok();
    let queued = call(client, &["test", "run", "--fresh", "--on", "runner"], 0);
    let id = queued["id"].as_str().unwrap();
    assert_eq!(queued["state"], "pending");
    assert_eq!(queued["commit"], client.main_commit());
    client.run_once_ok();
    let result = wait_status(client, runner, id, "passed");
    assert!(result["attempts"][0]["id"].is_string(), "{result}");
    assert_eq!(call(client, &["test", "run"], 0)["passed"], true);
    assert_eq!(
        call(runner, &["test", "stop", id], 1)["error"],
        "not_requester"
    );
    assert_eq!(
        call(client, &["test", "status", "--on", "runner"], 0)["jobs"][0]["id"],
        id
    );
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "pass\n");

    let more = call(
        client,
        &[
            "test",
            "run",
            "--on",
            &runner.machine_id()[..8],
            "--all",
            "--fresh",
        ],
        0,
    );
    let second = more["id"].as_str().unwrap();
    assert_ne!(id, second);
    call(client, &["test", "stop", second], 0);
    client.run_once_ok();
    wait_status(client, runner, second, "stopped");
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "pass\n");
}

#[test]
fn running_test_can_be_stopped_across_machines() {
    let cluster = Cluster::new("stop-test", &["runner", "client"]);
    let (runner, client) = (&cluster.machines[0], &cluster.machines[1]);
    install(&cluster);
    let started = cluster.root.join("started");
    runner.config(
        "aigit-test.cmd",
        &format!("touch '{}'; sleep 60", started.display()),
    );
    runner.run_once_ok();
    client.run_once_ok();
    let request = call(client, &["test", "run", "--on", "runner", "--fresh"], 0);
    let id = request["id"].as_str().unwrap();
    client.run_once_ok();
    wait_status(client, runner, id, "running");
    common::wait_for("测试命令开始", || started.exists());
    call(client, &["test", "stop", id], 0);
    client.run_once_ok();
    let result = wait_status(client, runner, id, "stopped");
    assert_eq!(result["attempts"][0]["state"], "interrupted", "{result}");
}

#[test]
fn receiver_can_run_an_independent_check_without_overwriting_shared_results() {
    let cluster = Cluster::new("independent-test", &["runner", "client"]);
    let (runner, client) = (&cluster.machines[0], &cluster.machines[1]);
    install(&cluster);
    let marker = cluster.root.join("break");
    let command = format!("test ! -f '{}'", marker.display());
    for machine in [client, runner] {
        machine.config("aigit-test.cmd", &command);
    }
    call(runner, &["test", "run"], 0);
    runner.run_once_ok();
    client.run_once_ok();
    runner.run_once_ok();
    std::fs::write(&marker, "").unwrap();
    let job = call(runner, &["test", "run", "--on", "client", "--fresh"], 0);
    runner.run_once_ok();
    let failed = wait_status(runner, client, job["id"].as_str().unwrap(), "failed");
    assert_eq!(failed["attempts"][0]["commit"], runner.main_commit());
    assert_eq!(failed["attempts"][0]["phase"], "remote");
    assert_eq!(call(client, &["test", "run"], 0)["passed"], true);
}
