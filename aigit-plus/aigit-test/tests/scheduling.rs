#[cfg(unix)]
use crate::common::Lab;
use crate::common::test_bin;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn command(home: &Path, dir: &Path) -> Command {
    let mut command = Command::new(test_bin());
    command
        .env("HOME", home)
        .env("XDG_STATE_HOME", home.join("state"))
        .env("AIGIT_INSTALL_ROOT", home.join("install"))
        .env("CARGO_HOME", home.join("cargo"))
        .env_remove("AIGIT_AGENT")
        .env_remove("CARGO_TARGET_DIR")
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

fn recent(home: &Path) -> Value {
    result(spawn(home, home, &["jobs", "--recent", "10", "--json"]))["recent"].take()
}

#[test]
fn exec_learns_across_agents_but_distinguishes_test_scopes() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let run = |agent: &str, long: bool| {
        let mut child = command(home, home);
        child
            .env("AIGIT_AGENT", agent)
            .env_remove("AIGIT_TEST_LONG");
        if long {
            child.env("AIGIT_TEST_LONG", "1");
        }
        let output = child
            .args(["exec", "--json", "--"])
            .arg(aigit_plugin_kit::platform::shell_program())
            .args(["-c", "exit 0", "private-argument"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    run("mock/a", false);
    run("mock/b", false);
    run("mock/b", true);
    let rows = recent(home);
    assert_eq!(rows.as_array().unwrap().len(), 3);
    assert!(!rows.to_string().contains("private-argument"));
    assert_eq!(rows[2]["agent"], "mock/a");
    assert_eq!(rows[1]["agent"], "mock/b");
    assert_eq!(rows[1]["test_key"], rows[2]["test_key"]);
    assert!(rows[2]["estimated_ms"].is_null());
    assert!(rows[2]["run_ms"].as_u64().unwrap() > 0);
    assert_eq!(rows[1]["estimated_ms"], rows[2]["run_ms"]);
    assert_ne!(rows[0]["test_key"], rows[1]["test_key"]);
    assert!(rows[0]["estimated_ms"].is_null());
    for row in rows.as_array().unwrap() {
        let submitted = row["submitted_at_ms"].as_u64().unwrap();
        let started = row["started_at_ms"].as_u64().unwrap();
        assert!(submitted > 0 && submitted <= started);
        assert!(started <= row["finished_at_ms"].as_u64().unwrap());
    }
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

#[cfg(unix)]
fn wait_for_queued(home: &Path, pid: u32) {
    wait_for(|| {
        jobs(home)["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["pid"] == pid && job["state"] == "waiting" && job["command"].is_null())
    });
}

#[cfg(unix)]
fn launch(lab: &Lab, dir: &Path, args: &[&str]) -> Child {
    command(&lab.root, dir)
        .env("PATH", crate::common::test_path([lab.bin_dir.clone()]))
        .env("AIGIT_EXE", crate::common::aigit_bin())
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
#[cfg(unix)]
fn exec_takes_no_worktree_hold_while_waiting_for_an_output() {
    let lab = Lab::new("exec-waiting");
    let home = &lab.root;
    let target = lab.connect("waiting");
    lab.write_exec(
        lab.bin_dir.join("cargo"),
        "#!/bin/sh\nif [ \"$1\" = build ]; then while [ ! -e \"$HOME/go\" ]; do sleep 0.05; done; fi\n",
    );
    let shared = home.join("shared-target");
    let shared = shared.to_str().unwrap();
    let args = |verb| {
        [
            "exec",
            "--json",
            "--",
            "cargo",
            verb,
            "--target-dir",
            shared,
        ]
    };
    let first = launch(&lab, home, &args("build"));
    wait_for_command(home, first.id());
    let queued = launch(&lab, &target, &args("check"));
    wait_for_queued(home, queued.id());
    let held = lab.aigit_ok(&target, &["hold"]);
    fs::write(home.join("go"), "").unwrap();
    assert_eq!(result(first)["passed"], true);
    assert_eq!(result(queued)["passed"], true);
    assert_eq!(held["held"], false, "{held}");
}

#[test]
#[cfg(unix)]
fn build_waiters_keep_order_without_holding_up_other_outputs() {
    let lab = Lab::new("build-queue");
    let home = &lab.root;
    let first = lab.connect("first");
    let peer = lab.connect("peer");
    lab.write_exec(
        lab.bin_dir.join("cargo"),
        r#"#!/bin/sh
echo "$1" >> "$HOME/order"
if [ "$1" = build ]; then
    while [ ! -e "$HOME/go" ]; do sleep 0.05; done
fi
"#,
    );
    lab.config("aigit-test.block.a.paths", "a/**");
    lab.config("aigit-test.block.a.cmd", "cargo check");
    lab.config("aigit-test.block.b.paths", "b/**");
    lab.config("aigit-test.block.b.cmd", "false");
    lab.write(&first, "a/file.txt", "changed");
    let build = launch(
        &lab,
        &first.join("a"),
        &["exec", "--json", "--", "cargo", "build"],
    );
    wait_for_command(home, build.id());
    wait_for(|| home.join("order").exists());
    let local = launch(&lab, &first, &["local", "--json"]);
    wait_for_queued(home, local.id());
    let later = launch(&lab, &first, &["exec", "--json", "--", "cargo", "test"]);
    wait_for_queued(home, later.id());
    let independent = launch(&lab, &peer, &["exec", "--json", "--", "cargo", "clippy"]);
    let order = || fs::read_to_string(home.join("order")).unwrap();
    wait_for(|| order().contains("clippy"));
    assert_eq!(result(independent)["passed"], true);
    assert_eq!(order(), "build\nclippy\n");
    fs::write(home.join("go"), "").unwrap();
    assert_eq!(result(build)["passed"], true);
    assert_eq!(result(local)["passed"], true);
    assert_eq!(result(later)["passed"], true);
    assert_eq!(order(), "build\nclippy\ncheck\ntest\n");
}

#[test]
#[cfg(unix)]
fn explicit_target_beats_environment_and_is_shared_across_worktrees() {
    let lab = Lab::new("target-queue");
    let home = &lab.root;
    let repo = lab.repo();
    let peer = lab.connect("peer");
    let cargo = lab.bin_dir.join("cargo");
    lab.write_exec(
        &cargo,
        r#"#!/bin/sh
touch "$HOME/$1"
if [ "$1" = build ]; then
    while [ ! -e "$HOME/go" ]; do sleep 0.05; done
fi
"#,
    );
    let run = |dir: &Path, args: &[&str]| {
        command(home, dir)
            .env("CARGO_TARGET_DIR", home.join("shared output"))
            .args(["exec", "--json", "--"])
            .arg(&cargo)
            .args(args)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = run(&repo, &["build"]);
    wait_for_command(home, first.id());
    let second = run(&peer, &["test", "--target-dir", "../shared output"]);
    wait_for_queued(home, second.id());
    let third = run(&repo, &["check", "--target-dir=own"]);
    wait_for(|| home.join("check").exists());
    assert_eq!(result(third)["passed"], true);
    assert!(!home.join("test").exists());
    fs::write(home.join("go"), "").unwrap();
    assert_eq!(result(first)["passed"], true);
    assert_eq!(result(second)["passed"], true);
    assert!(home.join("test").exists());
}

#[test]
#[cfg(unix)]
fn nested_plugin_uses_its_parents_target_ahead_of_a_waiting_peer() {
    let lab = Lab::new("nested-build");
    lab.install_mock_agent();
    let home = &lab.root;
    let repo = lab.repo();
    lab.link_bin(crate::common::aigit_bin(), "aigit");
    lab.write_exec(
        lab.bin_dir.join("cargo"),
        r#"#!/bin/sh
case "$1" in
    test) while [ ! -e "$HOME/go" ]; do sleep 0.05; done
          aigit test exec -- cargo check ;;
    check) touch "$HOME/nested" ;;
    build) test -e "$HOME/nested" ;;
esac
"#,
    );
    let outer = launch(&lab, &repo, &["exec", "--json", "--", "cargo", "test"]);
    wait_for_command(home, outer.id());
    let peer = launch(&lab, &repo, &["exec", "--json", "--", "cargo", "build"]);
    wait_for_queued(home, peer.id());
    fs::write(home.join("go"), "").unwrap();
    wait_for(|| home.join("nested").exists());
    assert_eq!(result(outer)["passed"], true);
    assert_eq!(result(peer)["passed"], true);
    let rows = recent(home);
    assert_eq!(rows.as_array().unwrap().len(), 3);
    for row in rows.as_array().unwrap() {
        assert_eq!(row["agent"], "mock/session", "{rows}");
    }
}

#[test]
#[cfg(unix)]
fn waiting_for_an_external_fast_lock_is_interruptible() {
    let lab = Lab::new("external-fast");
    let home = &lab.root;
    let dir = lab.test_state_dir().join("fast");
    let lock = aigit_test::state::WorkerLock::acquire_blocking(&dir).unwrap();
    let child = spawn(home, &lab.repo(), &["_fast"]);
    wait_for_queued(home, child.id());
    assert!(aigit_plugin_kit::platform::terminate_pid(child.id()));
    assert_eq!(child.wait_with_output().unwrap().status.code(), Some(143));
    assert_eq!(jobs(home)["jobs"], serde_json::json!([]));
    drop(lock);
}

#[test]
#[cfg(unix)]
fn busy_fast_checkout_leaves_room_for_other_work_and_preserves_each_lookup() {
    let lab = Lab::new("fast-queue");
    let home = &lab.root;
    let repo = lab.repo();
    let other = lab.connect("other");
    let base = lab.main();
    let gate = home.join("release");
    lab.config(
        "aigit-test.fastCmd",
        &format!("while [ ! -e '{}' ]; do sleep 0.05; done", gate.display()),
    );
    let lookup = ["fast", "--commit", &base, "--block", "@all", "--json"];
    let first = spawn(home, &other, &lookup);
    wait_for_command(home, first.id());
    let mut auto = spawn(home, &repo.join(".git"), &["_fast"]);
    wait_for_queued(home, auto.id());
    let manual = spawn(home, &repo, &lookup);
    wait_for_queued(home, manual.id());
    let latest = lab.land_file(&other, "b/file.txt", "new main\n");
    let mut event = spawn(home, &repo, &["_fast"]);
    wait_for_queued(home, event.id());
    let free = spawn(
        home,
        home,
        &["exec", "--json", "--", "sh", "-c", "touch free"],
    );
    wait_for(|| home.join("free").exists());
    assert_eq!(result(free)["passed"], true);
    fs::write(gate, "").unwrap();
    assert_eq!(result(first)["main"], base);
    assert_eq!(result(manual)["main"], base);
    assert!(auto.wait().unwrap().success());
    assert!(event.wait().unwrap().success());
    let path = lab.test_state_dir().join("fast/results.json");
    let published: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(published["main"], latest);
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
        bin.join("cargo"),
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
            .any(|job| {
                job["pid"] == second.id()
                    && job["waiting_for_shared_check"] == true
                    && job["state"] == "waiting"
            })
    });
    let third = spawn(
        &lab.root,
        &lab.root,
        &["exec", "--json", "--", "sh", "-c", "touch free"],
    );
    wait_for(|| lab.root.join("free").exists());
    assert_eq!(result(third)["passed"], true);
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
fn many_tests_run_side_by_side() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let script = "touch \"in-$1\"; while [ ! -e go ]; do sleep 0.05; done";
    let running: Vec<_> = (0..8)
        .map(|i| {
            let i = i.to_string();
            spawn(
                home,
                home,
                &["exec", "--json", "--", "sh", "-c", script, "sh", &i],
            )
        })
        .collect();
    wait_for(|| (0..8).all(|i| home.join(format!("in-{i}")).exists()));
    fs::write(home.join("go"), "").unwrap();
    for child in running {
        assert_eq!(result(child)["passed"], true);
    }
}

/// The clock of a real run is too slow for a test, so start inside a process
/// that has already been lowered, as a call nested in a long test is.
#[cfg(target_os = "linux")]
#[test]
fn a_command_and_all_its_children_follow_the_lowered_outer_test() {
    use std::os::unix::process::CommandExt;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let script = "sleep 30 & echo $! > child; while [ ! -e go ]; do sleep 0.05; done; kill %1";
    let mut outer = command(home, home);
    outer.args(["exec", "--json", "--", "bash", "-m", "-c", script]);
    outer
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let outer = outer.spawn().unwrap();
    wait_for(|| fs::read_to_string(home.join("child")).is_ok_and(|s| s.ends_with('\n')));
    let pid = jobs(home)["jobs"][0]["command"]["pid"].as_u64().unwrap();
    let nice = |pid: u64| -> i32 {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let after = stat.rsplit_once(')').unwrap().1;
        after.split_whitespace().nth(16).unwrap().parse().unwrap()
    };
    let before = nice(pid);
    let lowered = Command::new("renice")
        .args(["-n", "7", "-g", &outer.id().to_string()])
        .output()
        .unwrap();
    assert!(lowered.status.success(), "{lowered:?}");
    wait_for(|| nice(pid) == 7);
    fs::write(home.join("go"), "").unwrap();
    assert_eq!(result(outer)["passed"], true);
    assert!(before < 7);
}

#[cfg(unix)]
#[test]
fn interrupting_a_queued_job_removes_it_without_starting() {
    use aigit_plugin_kit::platform::terminate_pid;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let make = home.join("make");
    let make = make.to_str().unwrap();
    fs::write(make, "#!/bin/sh\nexec sh -c \"$1\"\n").unwrap();
    fs::set_permissions(make, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let first = spawn(
        home,
        home,
        &[
            "exec",
            "--json",
            "--",
            make,
            "while [ ! -e go ]; do sleep 0.05; done",
        ],
    );
    wait_for_command(home, first.id());
    let second = spawn(
        home,
        home,
        &["exec", "--json", "--", make, "touch did-start"],
    );
    wait_for(|| {
        jobs(home)["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["pid"] == second.id() && job["state"] == "waiting")
    });
    assert!(terminate_pid(second.id()));
    let exit = second.wait_with_output().unwrap().status.code();
    let still_running = jobs(home);
    fs::write(home.join("go"), "").unwrap();
    assert_eq!(result(first)["passed"], true);
    assert_eq!(exit, Some(143));
    assert!(!home.join("did-start").exists());
    assert_eq!(still_running["jobs"].as_array().unwrap().len(), 1);
    let rows = recent(home);
    let cancelled: Vec<_> = rows
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["started_at_ms"].is_null())
        .collect();
    assert_eq!(cancelled.len(), 1);
    assert!(cancelled[0]["submitted_at_ms"].is_number());
    assert!(cancelled[0]["run_ms"].is_null());
}
