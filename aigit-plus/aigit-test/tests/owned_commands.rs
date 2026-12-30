//! Only the processes and scratch space of the finished test belong to the runner.

#[cfg(unix)]
use crate::common;
use crate::common::Lab;
use aigit_test::platform;
use std::fs;
use std::process::Command;

#[test]
fn exec_trims_only_the_outer_cargo_build_when_enabled() {
    let lab = Lab::new("exec-trim");
    lab.link_bin(crate::common::aigit_bin(), "aigit");
    let root = lab.repo();
    lab.write(
        &root,
        "Cargo.toml",
        "[package]\nname='local'\nversion='0.1.0'\nedition='2021'\n",
    );
    lab.write(&root, "src/lib.rs", "pub fn n() {}\n");
    let cargo = env!("CARGO");
    let build = ["exec", "--", cargo, "check", "--offline"];
    let run = |args: &[&str]| {
        let result = lab.test_cmd(args);
        assert_eq!(result.code, 0, "{args:?} {result:?}");
    };
    run(&build);
    let dir = root.join("target/debug/build/local");
    let old = fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
    let dep = fs::File::open(old.join("fingerprint/dep-lib-local")).unwrap();
    dep.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(7200))
        .unwrap();
    let other = [
        "exec",
        "--",
        cargo,
        "check",
        "--offline",
        "--target-dir",
        "target/elsewhere",
    ];
    run(&other);
    assert!(old.exists());
    let elsewhere = root.join("target/elsewhere");
    // A standalone target below target can look like a Cargo platform directory.
    fs::write(elsewhere.join("CACHEDIR.TAG"), "").unwrap();
    let external = fs::read_dir(elsewhere.join("debug/build/local"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::File::open(external.join("fingerprint/dep-lib-local"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(7200))
        .unwrap();
    lab.config("aigit-test.trimBuilds", "false");
    let feature = ["exec", "--", cargo, "build", "--offline"];
    run(&feature);
    assert!(old.exists());
    lab.config("aigit-test.trimBuilds", "true");
    run(&[
        "exec",
        "--",
        "aigit",
        "test",
        "exec",
        "--",
        cargo,
        "build",
        "--offline",
    ]);
    assert!(old.exists());
    run(&feature);
    assert!(!old.exists());
    assert!(external.is_dir());
}

#[test]
fn successful_command_reaps_its_background_process() {
    check_leftover(0);
}

#[test]
fn failed_command_reaps_its_background_process() {
    check_leftover(17);
}

fn check_leftover(exit: i32) {
    let lab = Lab::new("owned-command");
    let pid_path = lab.root.join("background.pid");
    let script = format!(
        "sleep 60 </dev/null >/dev/null 2>&1 & echo $! > '{}'; exit {exit}",
        pid_path.display()
    );
    lab.config("aigit-test.cmd", &script);
    let (program, args) = aigit_plugin_kit::platform::sleep_command(60);
    let mut unrelated = aigit_plugin_kit::platform::ProcessGroupChild::spawn(
        Command::new(program).args(args).current_dir(lab.repo()),
    )
    .unwrap();

    let report = lab.test_run(false);
    let survived = unrelated.try_wait().unwrap().is_none();
    unrelated.kill_tree().unwrap();
    let pid: u32 = fs::read_to_string(pid_path)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let leaked = platform::is_process_alive(pid);
    if leaked {
        platform::kill_pid(pid);
    }
    assert!(
        !leaked,
        "command exited {exit} but its child {pid} remained"
    );
    assert!(survived, "unrelated command was terminated");
    assert_eq!(report["passed"], exit == 0, "{report}");
    assert_eq!(report["units"][0]["timed_out"], false, "{report}");
}

#[test]
fn local_exec_forwards_args_output_and_status_without_running_trunk_tests() {
    let lab = Lab::new("local-exec");
    lab.config("aigit-test.cmd", "exit 1");
    let script = r#"printf '%s\n' "$1" "$2"; echo 'from stderr' >&2; exit 23"#;
    let r = lab.test_cmd(&[
        "exec",
        "--",
        "sh",
        "-c",
        script,
        "script",
        "arg with spaces",
        "--json",
    ]);
    assert_eq!(r.code, 23, "{r:?}");
    assert_eq!(r.out.trim(), "arg with spaces\n--json");
    assert!(r.err.contains("from stderr"));
    let r = lab.test_cmd(&[
        "exec",
        "--json",
        "--",
        "sh",
        "-c",
        "echo test-output; exit 7",
    ]);
    assert_eq!(r.code, 7, "{r:?}");
    assert_eq!(r.json["exit_code"], 7);
    assert_eq!(r.json["passed"], false);
    assert!(r.err.contains("test-output"));
    assert!(lab.test_status()["last_tested"].is_null());
}

#[test]
fn local_exec_and_worker_remove_only_their_own_temp_files() {
    let lab = Lab::new("temp-owner");
    let shared = lab.root.join("shared");
    fs::create_dir(&shared).unwrap();
    let keep = shared.join("mine");
    fs::write(&keep, "preserve me").unwrap();
    let record = lab.root.join("temp-path");
    let script = format!(
        r#"set -eu
        test -d "$TMPDIR"
        test "$TEMP" = "$TMP" && test "$TEMP" = "$TMPDIR"
        test -z "${{GIT_CEILING_DIRECTORIES:-}}"
        echo "$TMPDIR" > '{}'
        mkdir "$TMPDIR/nested"
        if git -C "$TMPDIR/nested" rev-parse --git-dir >/dev/null 2>&1; then exit 1; fi
        git -C "$TMPDIR/nested" init -q
        git -C "$TMPDIR/nested" rev-parse --git-dir
        echo sample > "$TMPDIR/nested/file"
        "#,
        record.display()
    );
    let local = lab.test_cmd(&["exec", "--", "sh", "-c", &script]);
    assert_eq!(local.code, 0, "{local:?}");
    let local_tmp = fs::read_to_string(&record).unwrap();
    assert!(!std::path::Path::new(local_tmp.trim()).exists());
    lab.config("aigit-test.cmd", &script);
    let report = lab.test_run(false);
    assert_eq!(report["passed"], true, "{report}");
    let worker_tmp = fs::read_to_string(&record).unwrap();
    assert_ne!(local_tmp, worker_tmp);
    // 放在仓库里会让被测的程序把外层仓库当成自己的。
    assert!(!std::path::Path::new(worker_tmp.trim()).starts_with(lab.repo()));
    assert!(!std::path::Path::new(worker_tmp.trim()).exists());
    assert_eq!(fs::read_to_string(keep).unwrap(), "preserve me");
}

#[cfg(unix)]
#[test]
fn cancelled_local_test_reaps_group_and_scratch() {
    use aigit_plugin_kit::platform::terminate_pid;
    let lab = Lab::new("cancel-command");
    let record = lab.root.join("active");
    let script = r#"sleep 60 & echo $! > child; echo "$TMPDIR" > scratch; touch active; wait"#;
    let mut run = Command::new(common::AIGIT_TEST)
        .current_dir(&lab.root)
        .args(["exec", "--", "sh", "-c", script])
        .spawn()
        .unwrap();
    lab.wait_until("test child ready", || {
        assert!(run.try_wait().unwrap().is_none());
        record.exists()
    });
    let pid = fs::read_to_string(lab.root.join("child"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let scratch = fs::read_to_string(lab.root.join("scratch")).unwrap();
    assert!(platform::is_process_alive(pid));
    assert!(terminate_pid(run.id()));
    assert_eq!(run.wait().unwrap().code(), Some(143));
    assert!(!platform::is_process_alive(pid));
    assert!(!std::path::Path::new(scratch.trim()).exists());
}

#[test]
fn dead_worker_stale_child_group_is_cleaned_up_before_takeover() {
    let lab = Lab::new("dead-worker-stale-pgid");
    let started = lab.root.join("started");
    let child_pid_file = lab.root.join("orphan.pid");
    let scratch_file = lab.root.join("orphan.tmp");
    let script = format!(
        "if [ ! -f '{s}' ]; then echo partial; echo \"$TMPDIR\" > '{t}'; sleep 60 & echo $! > '{p}'; touch '{s}'; wait; fi",
        s = started.display(),
        t = scratch_file.display(),
        p = child_pid_file.display()
    );
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", &script]);

    let ev = format!(
        "{{\"seq\":1,\"time\":1,\"kind\":\"landed\",\"change\":\"x\",\"data\":{{\"main\":\"{}\"}}}}\n",
        lab.main()
    );
    let (out, _) = lab.call_on_event(&ev);
    assert_eq!(out.code, 0);

    lab.wait_until("worker starts and writes running pid", || {
        started.exists()
            && child_pid_file.exists()
            && lab.test_status()["running"]["pid"]
                .as_u64()
                .is_some_and(|p| p > 0)
    });

    let worker_pid = lab.test_status()["running"]["pid"].as_u64().unwrap() as u32;
    let orphan_pid: u32 = fs::read_to_string(&child_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(platform::is_process_alive(orphan_pid));

    let scratch = std::path::PathBuf::from(fs::read_to_string(&scratch_file).unwrap().trim());
    assert!(scratch.is_dir());

    // Kill ONLY the worker abruptly; do NOT manually kill its test child process group.
    platform::kill_pid(worker_pid);
    lab.wait_until("status detects dead worker", || {
        lab.test_status()["running"].is_null()
    });
    #[cfg(unix)]
    assert!(
        platform::is_process_alive(orphan_pid),
        "test setup expects orphan process group to survive abrupt worker SIGKILL"
    );
    #[cfg(windows)]
    lab.wait_until(
        "closing the job terminates the orphan on worker exit",
        || !platform::is_process_alive(orphan_pid),
    );

    // Takeover by foreground run must terminate the stale child process group automatically.
    let r = lab.test_run(false);
    assert_eq!(r["passed"], true, "{r}");
    let history = lab.test_cmd(&["history", "--json"]).json;
    let interrupted = &history["rounds"][0];
    assert_eq!(interrupted["settled"], false, "{history}");
    assert_eq!(interrupted["items"][0]["state"], "interrupted");
    let id = interrupted["attempts"][0]["id"].as_str().unwrap();
    let log = lab.test_cmd(&["log", id, "--json"]).json;
    assert_eq!(log["verified"], true);
    assert_eq!(
        fs::read(log["path"].as_str().unwrap()).unwrap(),
        b"partial\n"
    );
    assert_eq!(history["rounds"][1]["items"][0]["state"], "pass");
    assert!(
        !scratch.exists(),
        "orphan command's scratch survived takeover"
    );
    lab.wait_until("orphan child group terminated on takeover", || {
        !platform::is_process_alive(orphan_pid)
    });
}
