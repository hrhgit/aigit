#[cfg(unix)]
use crate::common::Lab;
use crate::common::{run_bin, test_bin};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn command(program: &Path, home: &Path, dir: &Path) -> Command {
    let mut command = Command::new(program);
    let bin = run_bin().parent().unwrap();
    command
        .env("HOME", home)
        .env("XDG_STATE_HOME", home.join("state"))
        .env("AIGIT_INSTALL_ROOT", home.join("install"))
        .env("CARGO_HOME", home.join("cargo"))
        .env_remove("AIGIT_AGENT")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("AIGIT_RUN_PARENT")
        .env("PATH", crate::common::test_path([bin.to_owned()]))
        .current_dir(dir)
        .stdin(Stdio::null());
    command
}

fn spawn(program: &Path, home: &Path, dir: &Path, args: &[&str]) -> Child {
    command(program, home, dir)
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
    result(spawn(run_bin(), home, home, &["jobs", "--json"]))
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
fn launch(lab: &Lab, program: &Path, dir: &Path, args: &[&str]) -> Child {
    command(program, &lab.root, dir)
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
fn aigit_run_and_local_wait_in_the_same_queue() {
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
    lab.config("aigit-test.block.a.cmd", "cargo doc");
    lab.config("aigit-test.block.b.paths", "b/**");
    lab.config("aigit-test.block.b.cmd", "false");
    lab.write(&first, "a/file.txt", "changed");
    let cargo = |dir: &Path, verb: &str| {
        let args = ["--json", "--", "cargo", verb];
        launch(&lab, run_bin(), dir, &args)
    };
    let build = cargo(&first.join("a"), "build");
    wait_for_command(home, build.id());
    wait_for(|| home.join("order").exists());
    let run = cargo(&first, "check");
    wait_for_queued(home, run.id());
    let local = launch(&lab, test_bin().as_ref(), &first, &["local", "--json"]);
    wait_for(|| {
        jobs(home)["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["source"] == "local" && job["state"] == "waiting")
    });
    let later = cargo(&first, "test");
    wait_for_queued(home, later.id());
    let independent = cargo(&peer, "clippy");
    let order = || fs::read_to_string(home.join("order")).unwrap();
    wait_for(|| order().contains("clippy"));
    assert_eq!(result(independent)["passed"], true);
    assert_eq!(order(), "build\nclippy\n");
    fs::write(home.join("go"), "").unwrap();
    for child in [build, run, local, later] {
        assert_eq!(result(child)["passed"], true);
    }
    assert_eq!(order(), "build\nclippy\ncheck\ndoc\ntest\n");
}

#[test]
#[cfg(unix)]
fn waiting_for_an_external_fast_lock_is_interruptible() {
    let lab = Lab::new("external-fast");
    let home = &lab.root;
    let dir = lab.test_state_dir().join("fast");
    let lock = aigit_test::state::WorkerLock::acquire_blocking(&dir).unwrap();
    let child = spawn(test_bin().as_ref(), home, &lab.repo(), &["_fast"]);
    wait_for_command(home, child.id());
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
    let first = spawn(test_bin().as_ref(), home, &other, &lookup);
    wait_for_command(home, first.id());
    let mut auto = spawn(test_bin().as_ref(), home, &repo.join(".git"), &["_fast"]);
    wait_for_queued(home, auto.id());
    let manual = spawn(test_bin().as_ref(), home, &repo, &lookup);
    wait_for_queued(home, manual.id());
    let latest = lab.land_file(&other, "b/file.txt", "new main\n");
    let mut event = spawn(test_bin().as_ref(), home, &repo, &["_fast"]);
    wait_for_queued(home, event.id());
    let free = spawn(
        run_bin(),
        home,
        home,
        &["--json", "--", "sh", "-c", "touch free"],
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
    let path = crate::common::test_path([bin, lab.bin_dir.clone()]);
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
        command(test_bin().as_ref(), &lab.root, dir)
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
    wait_for_command(&lab.root, second.id());
    let third = spawn(
        run_bin(),
        &lab.root,
        &lab.root,
        &["--json", "--", "sh", "-c", "touch free"],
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
