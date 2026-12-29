use crate::common::AIGIT_TEST;
#[cfg(unix)]
use crate::common::Lab;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn command(home: &Path, dir: &Path) -> Command {
    let mut command = Command::new(AIGIT_TEST);
    command
        .env("HOME", home)
        .env("XDG_STATE_HOME", home.join("state"))
        .env("CARGO_HOME", home.join("cargo"))
        .env_remove("AIGIT_TEST_PARENT_JOB")
        .current_dir(dir)
        .stdin(Stdio::null());
    command
}

fn spawn(home: &Path, dir: &Path, args: &[&str]) -> Child {
    command(home, dir)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn result(child: Child) -> Value {
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "condition did not become true");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn jobs(home: &Path) -> Value {
    result(spawn(home, home, &["jobs", "--json"]))
}

fn wait_for_command(home: &Path, pid: u32) {
    wait_for(|| {
        jobs(home)["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["pid"] == pid && job["command"]["pid"].as_u64().is_some())
    });
}

#[test]
#[cfg(unix)]
fn separate_repositories_share_the_same_fast_check_and_log() {
    let lab = Lab::new("same-fast-check");
    let origin = lab.repo();
    let other = lab.root.join("separate");
    lab.git(
        &lab.root,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    lab.aigit(&other, &["init"]);
    let commit = lab.main();

    let bin = lab.root.join("tools");
    fs::create_dir_all(&bin).unwrap();
    let log = lab.root.join("invocations");
    let gate = lab.root.join("release-check");
    lab.write_exec(
        &bin.join("cargo"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n  check) echo \"$AIGIT_TEST_BLOCK:$RUSTFLAGS\" >> \"{}\"; while [ ! -e \"{}\" ]; do sleep 0.05; done; echo verified;;\n  -V) echo cargo-mock;;\nesac\n",
            log.display(), gate.display(),
        ),
    );
    let path = crate::common::test_path([bin]);
    for dir in [&origin, &other] {
        lab.git(dir, &["config", "aigit-test.shareFast", "true"]);
        lab.git(
            dir,
            &["config", "aigit-test.fastCmd", "cargo check --all-targets"],
        );
        lab.git(
            dir,
            &[
                "config",
                "aigit-test.block.api.fastCmd",
                "cargo check --all-targets",
            ],
        );
        lab.git(dir, &["config", "aigit-test.block.api.cmd", "true"]);
    }
    // A different ordinary test is separate from the definition of the fast check.
    lab.git(
        &other,
        &["config", "aigit-test.block.api.cmd", "echo targeted suite"],
    );
    let run = |dir: &Path, flags: &str, args: &[&str]| {
        command(&lab.root, dir)
            .env("PATH", &path)
            .env("RUSTFLAGS", flags)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let lookup = [
        "fast",
        "--commit",
        &commit,
        "--block",
        "block:api",
        "--json",
    ];
    let first = run(&origin, "one", &lookup);
    wait_for_command(&lab.root, first.id());
    let second = run(&other, "one", &["run", "--json"]);
    wait_for(|| {
        jobs(&lab.root)["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["pid"] == second.id() && job["waiting_for_shared_check"] == true)
    });
    fs::write(&gate, "").unwrap();
    let first = result(first);
    assert_eq!(result(second)["passed"], true);
    let second = result(run(&other, "one", &lookup));
    assert_ne!(first["definition"], second["definition"]);
    assert_eq!(first["attempt"]["id"], second["attempt"]["id"]);
    let id = second["attempt"]["id"].as_str().unwrap();
    let log_path = other
        .join(".git/aigit/test/fast/attempts")
        .join(id)
        .join("output.log");
    assert_eq!(fs::read_to_string(log_path).unwrap(), "verified\n");
    assert_eq!(fs::read_to_string(&log).unwrap(), "api:one\n");

    let changed = result(run(&other, "two", &lookup));
    assert_ne!(second["environment"], changed["environment"]);
    let other_block = result(run(
        &other,
        "one",
        &["fast", "--commit", &commit, "--block", "@all", "--json"],
    ));
    assert_ne!(second["attempt"]["id"], other_block["attempt"]["id"]);
    let config = other.join(".git/aigit/test/fast/.cargo");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("config.toml"), "[build]\njobs = 3\n").unwrap();
    let external = result(run(&other, "one", &lookup));
    assert_ne!(second["attempt"]["id"], external["attempt"]["id"]);
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "api:one\napi:two\nall:one\napi:one\n"
    );
}

#[test]
fn job_limit_applies_across_directories_and_nested_tests_can_finish() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let a = home.join("first");
    let b = home.join("second");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    assert_eq!(
        result(spawn(home, home, &["jobs", "--limit", "1", "--json"]))["limit"],
        1
    );

    let exe = PathBuf::from(AIGIT_TEST);
    let exe = aigit_plugin_kit::platform::git_printed_path(&exe).unwrap_or(exe);
    let script = "while [ ! -e go ]; do sleep 0.05; done; \"$1\" -C \"$2\" exec -- sh -c 'echo nested > nested'";
    let first = spawn(
        home,
        &a,
        &[
            "exec",
            "--json",
            "--",
            "sh",
            "-c",
            script,
            "script",
            exe.to_str().unwrap(),
            b.to_str().unwrap(),
        ],
    );
    wait_for_command(home, first.id());
    let second = spawn(
        home,
        &b,
        &[
            "exec",
            "--json",
            "--",
            "sh",
            "-c",
            "test -e nested; echo second > second",
        ],
    );
    wait_for(|| {
        jobs(home)["jobs"].as_array().unwrap().iter().any(|job| {
            job["pid"] == second.id()
                && job["state"] == "waiting"
                && job["requested_command"]
                    .as_str()
                    .is_some_and(|cmd| cmd.contains("echo second"))
        })
    });
    assert!(!b.join("second").exists());
    fs::write(a.join("go"), "").unwrap();
    assert_eq!(result(first)["passed"], true);
    assert_eq!(result(second)["passed"], true);
    assert!(b.join("second").exists());
    assert_eq!(jobs(home)["jobs"], serde_json::json!([]));
}

#[cfg(unix)]
#[test]
fn interrupting_a_queued_job_removes_it_without_starting() {
    use aigit_plugin_kit::platform::terminate_pid;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    result(spawn(home, home, &["jobs", "--limit", "1", "--json"]));
    let first = spawn(
        home,
        home,
        &[
            "exec",
            "--json",
            "--",
            "sh",
            "-c",
            "while [ ! -e go ]; do sleep 0.05; done",
        ],
    );
    wait_for_command(home, first.id());
    let second = spawn(
        home,
        home,
        &["exec", "--json", "--", "sh", "-c", "touch did-start"],
    );
    wait_for(|| {
        jobs(home)["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["pid"] == second.id() && job["state"] == "waiting")
    });
    assert!(terminate_pid(second.id()));
    assert_eq!(second.wait_with_output().unwrap().status.code(), Some(143));
    assert!(!home.join("did-start").exists());
    assert_eq!(jobs(home)["jobs"].as_array().unwrap().len(), 1);
    fs::write(home.join("go"), "").unwrap();
    assert_eq!(result(first)["passed"], true);
}
