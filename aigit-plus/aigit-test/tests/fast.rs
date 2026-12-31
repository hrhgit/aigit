//! Fast compilation must not wait on, or publish results for, the test suite.
use crate::common::Lab;
use serde_json::{Value, json};
use std::fs;

fn fast(lab: &Lab) -> Value {
    let out = lab.test_cmd(&["_fast"]);
    assert_eq!(out.code, 0, "{} {}", out.err, out.out);
    serde_json::from_slice(&fs::read(lab.test_state_dir().join("fast/results.json")).unwrap())
        .unwrap()
}

fn lookup(lab: &Lab, dir: &std::path::Path, commit: &str, block: &str, flags: &str) -> Value {
    let out = lab.aigit_raw(
        dir,
        &[
            "test", "fast", "--commit", commit, "--block", block, "--json",
        ],
        &[
            ("RUSTFLAGS", flags),
            ("CODEX_THREAD_ID", dir.to_str().unwrap()),
        ],
        None,
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json["ok"], true);
    assert_eq!(out.json["main"], commit);
    assert_eq!(out.json["check"]["block"], block);
    out.json
}

#[test]
fn receiver_checks_latest_and_fills_skipped_baseline_without_touching_agents() {
    let mut lab = Lab::new("fast-receiver");
    lab.env.push(("RUSTFLAGS".into(), "receiver".into()));
    let agent = lab.connect("agent");
    lab.config("aigit.follow", "false");
    let slow = lab.root.join("slow");
    let runs = lab.root.join("runs");
    lab.config("aigit-test.runner", "0123456789abcdef0123456789abcdef");
    lab.config("aigit-test.cmd", &format!("touch '{}'", slow.display()));
    lab.config(
        "aigit-test.fastCmd",
        &format!(
            "test ! -e generated || exit 5; echo \"$AIGIT_TEST_COMMIT\" >> '{}'; touch generated; ! grep -q broken a/file.txt",
            runs.display()
        ),
    );
    let repo = lab.repo();
    lab.write(&repo, "a/file.txt", "broken\n");
    lab.git(&repo, &["commit", "-qam", "B"]);
    let b = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.write(&repo, "a/file.txt", "fixed\n");
    lab.git(&repo, &["commit", "-qam", "C"]);
    let c = lab.git(&repo, &["rev-parse", "HEAD"]);
    let advance = json!({"protocol":2,"op":"advance","commit":c,"shared":true});
    let out = lab.aigit_raw(&repo, &["request"], &[], Some(&advance.to_string()));
    assert_eq!(out.json["ok"], true, "{out:?}");
    assert_eq!(lab.main(), c);
    lab.write(&agent, "a/file.txt", "my work\n");
    lab.git(&agent, &["add", "a/file.txt"]);
    let index = lab.git(&agent, &["ls-files", "-s"]);
    let event = "{\"kind\":\"main_advanced\"}\n";
    assert_eq!(lab.call_on_event(event).0.code, 0);
    let latest = lab.test_state_dir().join("fast/results.json");
    lab.wait_until("receiver fast result", || latest.exists());
    let before = fs::read(&latest).unwrap();
    assert_eq!(lab.test_status()["fast"]["main"], c);
    assert_eq!(lab.test_status()["fast"]["checks"][0]["passed"], true);
    let flags = "receiver";
    let earlier = lookup(&lab, &agent, &b, "@all", flags);
    assert_eq!(earlier["check"]["passed"], false);
    assert_eq!(lookup(&lab, &repo, &b, "@all", flags), earlier);
    assert_eq!(
        lookup(&lab, &agent, &c, "@all", flags)["check"]["passed"],
        true
    );
    assert_eq!(fs::read_to_string(&runs).unwrap(), format!("{c}\n{b}\n"));
    assert_eq!(fs::read(&latest).unwrap(), before);
    for commit in [&b, &c] {
        let dir = lab.test_state_dir().join("fast/versions").join(commit);
        let entries: Vec<_> = fs::read_dir(dir).unwrap().map(Result::unwrap).collect();
        assert_eq!(entries.len(), 1);
        let record: Value = serde_json::from_slice(&fs::read(entries[0].path()).unwrap()).unwrap();
        assert_eq!(record["main"], commit.as_str());
    }
    assert!(!slow.exists());
    assert_eq!(lab.test_run(false)["skipped"], true);
    assert!(!slow.exists());
    assert!(!lab.test_state_dir().join("state.db").exists());
    assert!(!agent.join("generated").exists());
    let agent_git = lab.git(&agent, &["rev-parse", "--absolute-git-dir"]);
    assert!(
        !std::path::Path::new(&agent_git)
            .join("aigit-test-local.json")
            .exists()
    );
    assert_eq!(lab.read(&agent, "a/file.txt"), "my work\n");
    assert_eq!(lab.git(&agent, &["ls-files", "-s"]), index);
    assert_eq!(lab.main(), c);
}

#[test]
fn main_advance_during_baseline_lookup_wakes_latest_check() {
    let mut lab = Lab::new("fast-advance");
    lab.env.push(("RUSTFLAGS".into(), "first".into()));
    let w = lab.connect("author");
    let base = lab.main();
    let gate = lab.root.join("release");
    let started = lab.root.join("started");
    let log = lab.root.join("runs");
    lab.config("aigit-test.fastCmd", &format!(
        "echo \"$AIGIT_TEST_COMMIT\" >> '{}'; touch '{}'; while [ ! -f '{}' ]; do sleep 0.05; done",
        log.display(), started.display(), gate.display()
    ));
    let latest = std::thread::scope(|scope| {
        let pending = scope.spawn(|| lookup(&lab, &w, &base, "@all", "first"));
        lab.wait_until("baseline command started", || started.exists());
        let next = lab.land_file(&w, "b/file.txt", "new main\n");
        let event = lab.call_on_event("{\"kind\":\"landed\"}\n").0;
        fs::write(&gate, "go").unwrap();
        assert_eq!(event.code, 0);
        assert_eq!(pending.join().unwrap()["main"], base);
        next
    });
    let path = lab.test_state_dir().join("fast/results.json");
    lab.wait_until("latest fast result", || path.exists());
    assert_eq!(lab.test_status()["fast"]["main"], latest);
    assert_eq!(
        fs::read_to_string(log).unwrap(),
        format!("{base}\n{latest}\n")
    );
}

#[test]
fn concurrent_lookups_share_only_identical_checks() {
    let lab = Lab::new("fast-share");
    let a = lab.connect("a");
    let b = lab.connect("b");
    let commit = lab.main();
    let runs = lab.root.join("runs");
    let cmd = format!(
        "echo \"$AIGIT_TEST_BLOCK:$RUSTFLAGS\" >> '{}'",
        runs.display()
    );
    lab.config("aigit-test.fastCmd", &cmd);
    lab.config("aigit-test.block.api.cmd", "true");
    lab.config("aigit-test.block.api.fastCmd", &cmd);
    let barrier = std::sync::Barrier::new(2);
    let request = |dir: &std::path::Path| {
        barrier.wait();
        lookup(&lab, dir, &commit, "@all", "one")
    };
    let first = std::thread::scope(|scope| {
        let other = scope.spawn(|| request(&a));
        let result = request(&b);
        assert_eq!(other.join().unwrap(), result);
        result
    });
    assert_eq!(fs::read_to_string(&runs).unwrap(), "all:one\n");
    let changed = lookup(&lab, &a, &commit, "@all", "two");
    assert_ne!(first["environment"], changed["environment"]);
    assert_eq!(lookup(&lab, &b, &commit, "@all", "one"), first);
    lookup(&lab, &a, &commit, "block:api", "one");
    lab.config("aigit-test.fastCmd", &format!("{cmd}; false"));
    let changed = lookup(&lab, &b, &commit, "@all", "one");
    assert_eq!(changed["check"]["passed"], false);
    lab.config("aigit-test.jobs", "2");
    assert_ne!(
        lookup(&lab, &a, &commit, "@all", "one")["definition"],
        changed["definition"]
    );
    assert_eq!(
        fs::read_to_string(&runs).unwrap(),
        "all:one\nall:two\napi:one\nall:one\nall:one\n"
    );
}

#[test]
fn disabled_or_missing_fast_check_never_runs_a_slow_command() {
    let lab = Lab::new("fast-disabled");
    lab.config("aigit-test.cmd", "false");
    let commit = lab.main();
    let request = || lab.test_cmd(&["fast", "--commit", &commit, "--block", "@all", "--json"]);
    assert_ne!(request().code, 0);
    lab.config("aigit-test.fastCmd", "true");
    lab.config("aigit-test.mode", "off");
    assert_ne!(request().code, 0);
    assert_eq!(lab.call_on_event("{\"kind\":\"landed\"}\n").0.code, 0);
    assert!(!lab.test_state_dir().join("fast/results.json").exists());
    assert!(lab.test_status()["fast"].is_null());
}

#[cfg(unix)]
fn automatic_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.write_exec(
        lab.bin_dir.join("cargo"),
        r#"#!/bin/sh
case "$1" in
  -V) echo "cargo-${RUST_LOG-unset}" ;;
  check)
    if [ -n "$XPC_SERVICE_NAME$EDITOR_SESSION" ]; then : > "$HOME/has-editor-env"; fi
    echo "${RUST_LOG-unset}:${TERM_SESSION_ID-unset}:$RUSTFLAGS:$CARGO_BUILD_TARGET:$BUILD_MODE" >> "$HOME/checks"
    echo checked ;;
esac
"#,
    );
    lab.write_exec(
        lab.bin_dir.join("rustc"),
        "#!/bin/sh\necho 'host: example'\n",
    );
    lab.config(
        "aigit-test.fastCmd",
        "cargo check --workspace --all-targets",
    );
    lab.config("aigit-test.env", "BUILD_MODE=explicit");
    lab.env.push(("RUSTC".into(), "rustc".into()));
    lab.env.push(("RUSTFLAGS".into(), "one".into()));
    lab.env
        .push(("CARGO_BUILD_TARGET".into(), "target-a".into()));
    lab
}

#[cfg(unix)]
fn automatic_round(lab: &mut Lab, event: bool, host: &str, ready: impl Fn() -> bool) {
    for name in [
        "RUST_LOG",
        "TERM_SESSION_ID",
        "TERM_PROGRAM",
        "COLORTERM",
        "CODEX_SESSION_ID",
        "CODEX_TOOL_CALL_ID",
        "CLAUDE_SESSION_ID",
        "CLAUDE_CODE_SESSION_ID",
        "BUILD_MODE", // Overridden by aigit-test.env.
    ] {
        lab.env.push((name.into(), host.into()));
    }
    let output = if event {
        lab.call_on_event("{\"kind\":\"landed\"}\n").0
    } else {
        lab.test_cmd(&["_tick"])
    };
    assert_eq!(output.code, 0, "{output:?}");
    lab.wait_until("automatic fast command", ready);
    let dir = lab.test_state_dir().join("fast");
    drop(aigit_test::state::WorkerLock::acquire_blocking(&dir).unwrap());
}

#[test]
#[cfg(unix)]
fn tick_then_landing_share_the_actual_build_and_attempt() {
    let mut lab = automatic_lab("fast-automatic");
    let dir = lab.test_state_dir().join("fast");
    let latest = dir.join("results.json");
    let versions = dir.join("versions").join(lab.main());
    let checks = lab.root.join("checks");
    automatic_round(&mut lab, false, "daemon", || latest.exists());
    let first = lab.test_status()["fast"].clone();
    let record = || -> Value {
        let mut files = fs::read_dir(&versions).unwrap();
        let path = files.next().unwrap().unwrap().path();
        assert!(files.next().is_none());
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    };
    let original = record();
    assert_eq!(original["environment"], first["environment"]);
    assert_eq!(original["system"]["cargo"], "cargo-unset");
    assert_eq!(original["system"], original["attempt"]["system"]);
    assert!(original["system"]["inputs"].is_string());
    // Force the event worker past the snapshot shortcut to the version cache.
    fs::remove_file(&latest).unwrap();
    automatic_round(&mut lab, true, "terminal", || latest.exists());
    assert_eq!(lab.test_status()["fast"], first);
    assert_eq!(record(), original);
    let id = original["attempt"]["id"].as_str().unwrap();
    let attempt = dir.join("attempts").join(id);
    let saved: Value =
        serde_json::from_slice(&fs::read(attempt.join("record.json")).unwrap()).unwrap();
    assert_eq!(saved["id"], id);
    assert_eq!(saved["system"], original["system"]);
    assert_eq!(lab.read(&attempt, "output.log"), "checked\n");
    assert_eq!(fs::read_dir(dir.join("attempts")).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(&checks).unwrap(),
        "unset:unset:one:target-a:explicit\n"
    );

    lab.env.push(("RUSTFLAGS".into(), "two".into()));
    automatic_round(&mut lab, false, "daemon", || {
        fs::read_to_string(&checks).unwrap().contains(":two:")
    });
    lab.env
        .push(("CARGO_BUILD_TARGET".into(), "target-b".into()));
    automatic_round(&mut lab, true, "terminal", || {
        fs::read_to_string(&checks).unwrap().contains(":target-b:")
    });
    let config = dir.join(".cargo");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("config.toml"), "[build]\njobs = 2\n").unwrap();
    automatic_round(&mut lab, false, "daemon", || {
        fs::read_to_string(&checks).unwrap().lines().count() == 4
    });
    lab.git(
        &lab.repo(),
        &["config", "--add", "aigit-test.env", "RUST_LOG=chosen"],
    );
    automatic_round(&mut lab, true, "terminal", || {
        fs::read_to_string(&checks).unwrap().contains("chosen:")
    });
    lab.env.push(("RUSTUP_TOOLCHAIN".into(), "other".into()));
    automatic_round(&mut lab, false, "daemon", || {
        fs::read_to_string(&checks).unwrap().lines().count() == 6
    });
    assert_eq!(fs::read_dir(versions).unwrap().count(), 6);
    assert_eq!(fs::read_dir(dir.join("attempts")).unwrap().count(), 6);
}

#[test]
#[cfg(unix)]
fn cargo_inherits_project_inputs_and_reuses_only_matching_runs() {
    let mut lab = automatic_lab("fast-project-env");
    lab.write_exec(
        lab.bin_dir.join("cargo"),
        r#"#!/bin/sh
case "$1" in
  -V) echo "cargo-$PROJECT_SCHEMA" ;;
  check)
    echo "$PROTOC:$SQLX_OFFLINE:$PYO3_PYTHON:$AIGIT_BUILD_COMMIT:$AIGIT_BUILD_DIRTY:$PROJECT_SCHEMA:$BUILD_MODE" >> "$HOME/inputs" ;;
esac
"#,
    );
    for (name, value) in [
        ("PROTOC", "protoc-a"),
        ("SQLX_OFFLINE", "true"),
        ("PYO3_PYTHON", "python3"),
        ("AIGIT_BUILD_COMMIT", "abc123"),
        ("AIGIT_BUILD_DIRTY", "0"),
        ("PROJECT_SCHEMA", "v1"),
    ] {
        lab.env.push((name.into(), value.into()));
    }
    let commit = lab.main();
    let current = |lab: &Lab| lookup(lab, &lab.repo(), &commit, "@all", "one");
    let inputs = lab.root.join("inputs");
    automatic_round(&mut lab, true, "terminal", || inputs.exists());
    let first = current(&lab);
    assert_eq!(first["system"]["cargo"], "cargo-v1");
    lab.env.push(("PROJECT_SCHEMA".into(), "v2".into()));
    automatic_round(&mut lab, false, "daemon", || {
        fs::read_to_string(&inputs).unwrap().contains(":v2:")
    });
    let changed = current(&lab);
    assert_ne!(first["environment"], changed["environment"]);
    assert_ne!(first["attempt"]["id"], changed["attempt"]["id"]);
    assert_eq!(changed["system"]["cargo"], "cargo-v2");
    lab.env.push(("PROJECT_SCHEMA".into(), "v1".into()));
    assert_eq!(current(&lab), first);
    lab.env.push(("PROTOC".into(), "protoc-b".into()));
    assert_ne!(current(&lab)["environment"], first["environment"]);
    assert_eq!(
        fs::read_to_string(inputs).unwrap(),
        "protoc-a:true:python3:abc123:0:v1:explicit\n\
         protoc-a:true:python3:abc123:0:v2:explicit\n\
         protoc-b:true:python3:abc123:0:v1:explicit\n"
    );
}

#[test]
#[cfg(unix)]
fn isolated_cargo_check_uses_the_same_inputs_from_the_service_and_the_editor() {
    let mut lab = automatic_lab("fast-stable-environment");
    lab.config("aigit-test.isolateFastCargo", "true");
    let dir = lab.test_state_dir().join("fast");
    let latest = dir.join("results.json");
    lab.env.push(("XPC_SERVICE_NAME".into(), "daemon".into()));
    automatic_round(&mut lab, false, "daemon", || latest.exists());
    let original = lab.test_status()["fast"].clone();
    fs::remove_file(&latest).unwrap();
    lab.env.push(("XPC_SERVICE_NAME".into(), "editor".into()));
    lab.env.push(("EDITOR_SESSION".into(), "private".into()));
    automatic_round(&mut lab, true, "editor", || latest.exists());
    assert_eq!(lab.test_status()["fast"], original);
    assert!(!lab.root.join("has-editor-env").exists());
    assert_eq!(fs::read_dir(dir.join("attempts")).unwrap().count(), 1);
    let checks = lab.root.join("checks");
    lab.env.push(("RUSTFLAGS".into(), "two".into()));
    automatic_round(&mut lab, false, "daemon", || {
        fs::read_to_string(&checks).unwrap().contains(":two:")
    });
    assert!(!lab.root.join("has-editor-env").exists());
    assert_eq!(
        fs::read_to_string(checks).unwrap(),
        "unset:unset:one:target-a:explicit\nunset:unset:two:target-a:explicit\n"
    );
}

#[test]
#[cfg(unix)]
fn script_reuse_tracks_only_visible_session_variables() {
    let mut lab = Lab::new("fast-script-session");
    lab.config(
        "aigit-test.fastCmd",
        r#"echo "$CLAUDE_SESSION_ID:${CLAUDE_CODE_SESSION_ID-unset}" >> "$HOME/scripts""#,
    );
    let commit = lab.main();
    let current = |lab: &Lab| lookup(lab, &lab.repo(), &commit, "@all", "one");
    lab.env.push(("CLAUDE_SESSION_ID".into(), "first".into()));
    lab.env.push(("CLAUDE_CODE_SESSION_ID".into(), "a".into()));
    let first = current(&lab);
    lab.env.push(("CLAUDE_CODE_SESSION_ID".into(), "b".into()));
    assert_eq!(current(&lab), first);
    lab.env.push(("CLAUDE_SESSION_ID".into(), "second".into()));
    assert_ne!(current(&lab)["environment"], first["environment"]);
    assert_eq!(
        lab.read(&lab.root, "scripts"),
        "first:unset\nsecond:unset\n"
    );
}

#[test]
#[cfg(unix)]
fn landing_then_tick_rerun_only_the_environment_dependent_script() {
    let mut lab = automatic_lab("fast-mixed");
    lab.config("aigit-test.runner", "0123456789abcdef0123456789abcdef");
    lab.config("aigit-test.block.api.cmd", "true");
    lab.config(
        "aigit-test.block.api.fastCmd",
        r#"echo "$RUST_LOG:$TERM_SESSION_ID" >> "$HOME/scripts""#,
    );
    let scripts = lab.root.join("scripts");
    automatic_round(&mut lab, true, "terminal", || scripts.exists());
    automatic_round(&mut lab, false, "daemon", || {
        fs::read_to_string(&scripts).unwrap().contains("daemon")
    });
    assert_eq!(
        fs::read_to_string(scripts).unwrap(),
        "terminal:terminal\ndaemon:daemon\n"
    );
    assert_eq!(
        lab.read(&lab.root, "checks"),
        "unset:unset:one:target-a:explicit\n"
    );
    let status = lab.test_status();
    assert_eq!(status["fast"]["checks"].as_array().unwrap().len(), 2);
}

#[test]
fn foreground_commands_run_even_with_a_cached_fast_pass_and_busy_worker() {
    let lab = Lab::new("fast-foreground");
    let w = lab.connect("author");
    let cmd = "cat a/file.txt; ! grep -q broken a/file.txt";
    lab.config("aigit-test.block.api.paths", "a/**");
    lab.config("aigit-test.block.api.cmd", cmd);
    lab.config("aigit-test.block.other.paths", "b/**");
    lab.config("aigit-test.block.other.cmd", "true");
    lab.config("aigit-test.block.api.fastCmd", cmd);
    assert_eq!(fast(&lab)["checks"][0]["passed"], true);
    let _busy = aigit_test::state::WorkerLock::acquire_blocking(&lab.test_state_dir().join("fast"))
        .unwrap();
    lab.write(&w, "a/file.txt", "broken\n");
    let local = lab.aigit_raw(&w, &["test", "local", "--json"], &[], None);
    assert_eq!(local.code, 1, "{local:?}");
    assert!(local.err.contains("broken"));
    let exec = lab.aigit_raw(
        &w,
        &["test", "exec", "--", "sh", "-c", "cat a/file.txt; exit 7"],
        &[],
        None,
    );
    assert_eq!(exec.code, 7);
    assert_eq!(exec.out, "broken\n");
    lab.write(&w, "broken.rs", "fn main() { let _: u32 = false; }\n");
    let compiler = lab.run_program(
        std::path::Path::new("rustc"),
        &w,
        &["--emit=metadata", "broken.rs"],
        &[],
        None,
    );
    assert_eq!(compiler.code, 1, "{compiler:?}");
    assert!(compiler.err.contains("E0308"));
    assert_eq!(lab.test_status()["fast"]["checks"][0]["passed"], true);
}

#[test]
fn baseline_returns_real_cargo_errors_and_keeps_the_latest_report() {
    let lab = Lab::new("fast-cargo");
    let w = lab.connect("author");
    lab.write(
        &w,
        "Cargo.toml",
        "[package]\nname='diagnostic'\nversion='0.1.0'\nedition='2021'\n[workspace]\n",
    );
    let base = lab.land_file(&w, "src/lib.rs", "pub fn f() -> u32 { false }\n");
    let latest = lab.land_file(&w, "src/lib.rs", "pub fn f() -> u32 { 1 }\n");
    lab.config(
        "aigit-test.fastCmd",
        "cargo check --offline --message-format=json",
    );
    let report = fast(&lab);
    assert_eq!(report["main"], latest);
    assert_eq!(report["checks"][0]["passed"], true);
    let failure = lookup(&lab, &w, &base, "@all", "");
    assert_eq!(failure["check"]["passed"], false);
    assert_eq!(failure["check"]["diagnostics"][0]["code"], "E0308");
    assert_eq!(failure["check"]["diagnostics"][0]["path"], "src/lib.rs");
    assert_eq!(lookup(&lab, &w, &base, "@all", ""), failure);
    assert_eq!(lab.test_status()["fast"], report);
    assert!(!w.join("target").exists());
}

#[test]
fn compile_failure_is_confirmed_attributed_and_cleared_independently() {
    let lab = Lab::new("fast-compile");
    lab.install_mock_agent();
    let compiler = json!({"reason":"compiler-message", "target":{"name":"pkg"},
        "message":{"level":"error","code":{"code":"E0061"},
        "spans":[{"is_primary":true,"file_name":"a/file.txt","line_start":1,"column_start":2}]}});
    let end = json!({"reason":"build-finished","success":false});
    let check =
        format!("if grep -q broken a/file.txt; then echo '{compiler}'; echo '{end}'; exit 1; fi");
    lab.git(&lab.repo(), &["config", "aigit-test.fastCmd", &check]);
    fs::create_dir_all(lab.test_state_dir()).unwrap();
    let slow = aigit_test::state::WorkerLock::acquire_blocking(&lab.test_state_dir()).unwrap();
    assert_eq!(fast(&lab)["main"], lab.main());
    drop(slow);
    let w = lab.connect("author");
    let commit = lab.land_file(&w, "a/file.txt", "broken\n");
    let result = fast(&lab);
    assert_eq!(lab.test_status()["fast"], result);
    let issue = &result["checks"][0];
    assert_eq!(issue["culprit"], commit, "{result}");
    assert_eq!(issue["dir"], w.to_str().unwrap());
    assert_eq!(issue["diagnostics"][0]["code"], "E0061");
    assert!(
        lab.agent_log()
            .contains(&format!("aigit-test:@all:{commit}"))
    );
    assert!(!lab.agent_log().contains("aigit-test-fast:"));
    assert!(lab.test_state_dir().join("state.db").exists());
    assert!(lab.aigit_ok(&w, &["status"])["main_note"].is_null());
    lab.land_file(&w, "a/file.txt", "fixed\n");
    assert_eq!(fast(&lab)["checks"][0]["passed"], true);
    assert!(lab.agent_log().contains("--clear"));
}

#[test]
fn event_schedules_fast_check_even_without_slow_tests() {
    let lab = Lab::new("fast-event");
    let event = "{\"kind\":\"main_advanced\"}\n";
    assert_eq!(lab.call_on_event(event).0.code, 0);
    let file = lab.test_state_dir().join("fast/results.json");
    assert!(!file.exists());
    lab.git(&lab.repo(), &["config", "aigit-test.fastCmd", "true"]);
    assert_eq!(lab.call_on_event(event).0.code, 0);
    lab.wait_until("fast result", || file.exists());
    assert_eq!(fast(&lab)["checks"][0]["passed"], true);
    lab.git(&lab.repo(), &["config", "aigit-test.fastCmd", "false"]);
    let result = fast(&lab);
    assert_eq!(result["checks"][0]["passed"], false);
    assert!(result["checks"][0]["culprit"].is_null());
}

#[test]
fn first_event_checks_parent_and_disabling_removes_the_diagnosis() {
    let lab = Lab::new("first-fast");
    lab.install_mock_agent();
    lab.git(&lab.repo(), &["config", "aigit-test.block.api.cmd", "true"]);
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.api.paths", "a/**"],
    );
    let key = "aigit-test.block.api.fastCmd";
    lab.git(&lab.repo(), &["config", key, "! grep -q broken a/file.txt"]);
    let w = lab.connect("author");
    lab.write(&w, "b/file.txt", "unrelated work\n");
    let commit = lab.land_file(&w, "a/file.txt", "broken\n");
    let report = fast(&lab);
    assert_eq!(report["checks"][0]["block"], "block:api");
    assert_eq!(report["checks"][0]["culprit"], commit);
    let log = lab.agent_log();
    assert!(log.contains("a/file.txt"), "{log}");
    assert!(!log.contains("b/file.txt"), "{log}");
    lab.git(&lab.repo(), &["config", "--unset", key]);
    assert_eq!(lab.test_cmd(&["_fast"]).code, 0);
    assert!(lab.test_status()["fast"].is_null());
    assert!(lab.agent_log().contains("--clear"));
}

#[test]
fn regular_suite_exports_only_confirmed_cargo_failures() {
    let lab = Lab::new("cargo-diagnostics");
    lab.install_mock_agent();
    let w = lab.connect("author");
    lab.write(
        &w,
        "Cargo.toml",
        "[package]\nname='diagnostic'\nversion='0.1.0'\nedition='2021'\n\n[workspace]\n",
    );
    lab.land_file(&w, "src/lib.rs", "pub fn f() -> u32 { 1 }\n");
    let command = "cargo check --offline --message-format=json";
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", command]);
    assert_eq!(lab.test_run(false)["passed"], true);
    let commit = lab.land_file(&w, "src/lib.rs", "pub fn f() -> u32 { false }\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let results = || -> Value {
        serde_json::from_slice(&fs::read(lab.test_state_dir().join("results.json")).unwrap())
            .unwrap()
    };
    let report = results();
    assert_eq!(report["main"], commit);
    assert_eq!(report["checks"][0]["culprit"], commit, "{report}");
    assert_eq!(report["checks"][0]["diagnostics"][0]["code"], "E0308");
    lab.land_file(&w, "src/lib.rs", "pub fn f() -> u32 { 2 }\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(results()["checks"], json!([]));
}
