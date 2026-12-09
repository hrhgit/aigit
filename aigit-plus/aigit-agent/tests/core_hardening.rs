//! Regression tests for pure-upside fixes: CLI `--json`/stderr contract,
//! private `0600` state files, first shell-edit `step.files`, deleted worktree
//! pruning & phantom alarms, `AIGIT_DIR` consistency, lock-free wake I/O,
//! `PreToolUse` short-circuit, and `dsh` bridge stderr forwarding.

mod common;

use common::wake::{agy_session_start, agy_stop, tell_cmd, wake_token_raw, write_agy_log};
use common::{Scene, bin_dir, wait_for};
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn run_aigit(scene: &Scene, cwd: &std::path::Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(bin_dir().join("aigit"));
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.output().expect("run aigit")
}

#[test]
fn leading_json_and_human_error_contract() {
    let scene = Scene::new("cli-contract", &["a"]);
    let a = scene.dir("a");

    // `aigit --json agent <cmd>` passes `--json` before the subcommand.
    for args in [
        &["--json", "agent", "install"][..],
        &["--json", "agent", "status"],
        &["--json", "agent", "wake-token"],
        &[
            "--json", "agent", "tell", "--key", "k1", "--todo", "--text", "fix",
        ],
        &["--json", "agent", "uninstall"],
    ] {
        let out = run_aigit(&scene, &a, args);
        assert!(
            out.status.success(),
            "{args:?} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let parsed: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "{args:?} stdout not JSON ({e}): {}",
                String::from_utf8_lossy(&out.stdout)
            )
        });
        assert_eq!(parsed["ok"], true, "{args:?}: {parsed}");
    }

    // Without `--json`, `install` / `uninstall` print human text, NOT raw JSON.
    for args in [&["agent", "install"][..], &["agent", "uninstall"]] {
        let out = run_aigit(&scene, &a, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.trim_start().starts_with('{'),
            "{args:?} printed JSON without --json: {stdout}"
        );
        assert!(stdout.contains("aigit-agent"), "{args:?}: {stdout}");
    }

    // Without `--json`, errors go to stderr as human text (stdout stays empty).
    for args in [
        &["agent", "status"][..],
        &["agent", "wake-token"],
        &["agent", "status", "--unknown-flag"],
    ] {
        let cwd = if args.contains(&"--unknown-flag") {
            &a
        } else {
            &scene.home
        };
        let out = run_aigit(&scene, cwd, args);
        assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
        assert!(
            out.stdout.is_empty(),
            "{args:?} wrote to stdout on human error: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.trim().is_empty(), "{args:?} empty stderr");
        assert!(!stderr.trim_start().starts_with('{'), "{args:?}: {stderr}");
    }

    // Unknown flags on `status --json` return usage error instead of being silently ignored.
    let bad = run_aigit(&scene, &a, &["--json", "agent", "status", "--bogus"]);
    assert!(!bad.status.success());
    let val: Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(val["ok"], false);
    assert_eq!(val["error"], "usage");
}

#[cfg(unix)]
#[test]
fn state_file_with_wake_secret_is_private_0600() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("state-0600", &["a"]);
    let payload = json!({
        "hook": "session-start",
        "dsh_event": "agent/created",
        "session_id": "sess-secret",
        "cwd": scene.dir("a"),
        "source": "startup",
        "aigit_wake": {"port": 45678, "token": "super-secret-token"}
    });
    let out = scene.host_hook("dsh", "session-start", &payload);
    assert!(out.status.success(), "{out:?}");

    let mode = fs::metadata(scene.state_file("a"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "DirState file must be 0600, got {mode:o}");

    // Read log written via `readlog::write_whole` must also be private (0600).
    scene.read_file("a", "sess-secret", "f.txt");
    let root = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    let key = aigit_agent::core::state::key(&root);
    let read_log = scene.data().join("agent/reads").join(format!("{key}.log"));
    let read_mode = fs::metadata(&read_log).unwrap().permissions().mode() & 0o777;
    assert_eq!(read_mode, 0o600, "read log must be 0600, got {read_mode:o}");
}

#[test]
fn first_shell_edit_on_new_change_preserves_step_files() {
    let scene = Scene::new("shell-first-edit", &["a"]);
    scene.session_start("a", "s1");
    let told = scene.agent(
        &scene.dir("a"),
        &[
            "tell",
            "--key",
            "note-g",
            "--path",
            "g.txt",
            "--text",
            "aigit-bigfile：注意 g.txt",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");

    // First edit on a brand-new change is made by a shell tool (writes == None).
    scene.write("a", "g.txt", "changed by shell\n");
    let reply = scene.bash("a", "s1", "echo 'changed by shell' > g.txt");
    let said = Scene::said(&reply);
    assert!(
        said.contains("注意 g.txt"),
        "note hung on g.txt must be delivered on first shell edit: {said:?}"
    );
    let st = scene.state("a");
    assert_eq!(st["landing"]["batch"], json!(["g.txt"]), "{st}");
    assert!(
        st["session"].get("writers").is_none(),
        "writers must live in <key>.seen.json sidecar, not inline in <key>.json: {st}"
    );
    assert_eq!(st["session"]["last_files"][""], json!(["g.txt"]), "{st}");
    // Verify ownership behaviorally: a new word hung on g.txt is attributed to main ("").
    let told2 = scene.agent(
        &scene.dir("a"),
        &[
            "tell",
            "--key",
            "owner-g",
            "--path",
            "g.txt",
            "--text",
            "owner check on g.txt",
        ],
    );
    assert_eq!(told2["ok"], true, "{told2}");
    let held = scene.agent_status("a")["held"].clone();
    assert_eq!(
        held.as_array()
            .unwrap()
            .iter()
            .find(|h| h["key"] == "owner-g")
            .and_then(|h| h["owner"].as_str()),
        Some(""),
        "writer attribution for g.txt must survive sidecar storage: {held}"
    );

    // Moving to a new place afterwards (Doc `g.txt` -> Code `src/new_mod.rs`) must trigger
    // Signal 4 and land the shell edit without landing `src/new_mod.rs`.
    let first_version = scene.version("a");
    scene.edit("a", "s1", "src/new_mod.rs", "pub fn f() {}\n");
    let queue = scene.queue();
    assert!(!queue.is_empty(), "Signal 4 must land the first shell edit");
    assert_eq!(queue[0]["version"], first_version);
    scene.settle();
    assert_eq!(scene.on_main("g.txt").unwrap(), "changed by shell\n");
    assert!(scene.on_main("src/new_mod.rs").is_none());
}

#[test]
fn deleted_worktree_is_pruned_and_never_raises_phantom_waiting_alarm() {
    let scene = Scene::new("deleted-wt", &["a", "b", "c"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.config("aigit-agent.alarmAfter", "0");

    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.session_start("c", "sc");
    // Give `c` a real pending todo before deleting both `b` and `c`.
    let told = scene.agent(
        &scene.dir("c"),
        &["tell", "--key", "fix-c", "--todo", "--text", "修 c"],
    );
    assert_eq!(told["ok"], true, "{told}");

    // Inject a stale `stirred` stamp on `b` while `b` has zero todos, then delete `b` and `c`.
    let b_state_path = scene.state_file("b");
    let c_state_path = scene.state_file("c");
    let mut b_state: Value = serde_json::from_slice(&fs::read(&b_state_path).unwrap()).unwrap();
    b_state["inbox"]["stirred"] = json!(1);
    fs::write(&b_state_path, serde_json::to_vec(&b_state).unwrap()).unwrap();

    fs::remove_dir_all(scene.dir("b")).unwrap();
    fs::remove_dir_all(scene.dir("c")).unwrap();

    // Even before `on-event` runs, `status` must NOT emit a phantom `waiting` alarm for `b`.
    let before = scene.agent(&scene.repo, &["status", "--json"]);
    let b_entry = before["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["dir"] == b_state["dir"]);
    assert!(
        b_entry.is_some_and(|d| d["alarms"].as_array().unwrap().is_empty()),
        "deleted dir with stale stirred and zero todos must not raise waiting alarm: {before}"
    );

    // Advance main via `a` -> `on-event` prunes stale `b`, keeps `c`'s unresolved todo,
    // and never stamps `stirred` onto `c`.
    scene.edit("a", "sa", "f.txt", "one\nupdated\nthree\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.aigit(&scene.repo, &["plugin", "run"]);
    wait_for("b pruned", || !b_state_path.exists());
    // Lock file must NOT be unlinked by `Locked::remove` (preserves flock inode identity).
    let b_lock_path = b_state_path.with_extension("lock");
    assert!(
        b_lock_path.exists(),
        "lock file must stay on disk after pruning state: {}",
        b_lock_path.display()
    );

    let after = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        !after["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["dir"] == b_state["dir"]),
        "stale deleted worktree `b` must be pruned from status: {after}"
    );
    let c_state: Value = serde_json::from_slice(&fs::read(&c_state_path).unwrap()).unwrap();
    assert!(
        c_state["inbox"]["stirred"].is_null(),
        "deleted worktree `c` must not be stamped stirred: {c_state}"
    );
    assert_eq!(
        c_state["inbox"]["words"].as_array().map(Vec::len),
        Some(1),
        "deleted worktree `c` unresolved todo must be preserved: {c_state}"
    );
}

#[test]
fn aigit_dir_env_is_always_ignored_in_favor_of_common_aigit() {
    let scene = Scene::new("ignore-aigit-dir", &["a"]);
    // Even an AIGIT_DIR inside this repo's git common dir is ignored; data dir is always `<common>/aigit`.
    let custom = scene.repo.join(".git").join("custom-aigit-data");
    fs::create_dir_all(custom.join("hooks")).unwrap();

    let run_with_dir = |cwd: &std::path::Path, env_dir: &std::path::Path, args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        scene.env(&mut cmd);
        cmd.env("AIGIT_DIR", env_dir);
        cmd.output().unwrap()
    };

    let tok = run_with_dir(&scene.dir("a"), &custom, &["--json", "wake-token"]);
    assert!(tok.status.success(), "{tok:?}");
    assert!(scene.data().join("agent/wake-token").is_file());
    assert!(!custom.join("agent/wake-token").exists());

    let told = run_with_dir(
        &scene.dir("a"),
        &custom,
        &["tell", "--key", "k", "--todo", "--text", "common dir"],
    );
    assert!(told.status.success(), "{told:?}");
    assert!(scene.data().join("agent/dirs").is_dir());
    assert!(!custom.join("agent/dirs").exists());

    let st = run_with_dir(&scene.dir("a"), &custom, &["--json", "status"]);
    assert!(st.status.success(), "{st:?}");
    let parsed: Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(parsed["held"].as_array().map(Vec::len), Some(1), "{parsed}");

    // A leaked AIGIT_DIR from another repository is ignored by CLI and `on-event` alike.
    let foreign = scene.root.join("other-repo-aigit");
    fs::create_dir_all(foreign.join("hooks")).unwrap();
    let tok_foreign = run_with_dir(&scene.dir("a"), &foreign, &["--json", "wake-token"]);
    assert!(tok_foreign.status.success(), "{tok_foreign:?}");
    assert!(
        scene.data().join("agent/wake-token").is_file(),
        "must always use current repo's .git/aigit"
    );
    assert!(
        !foreign.join("agent/wake-token").exists(),
        "must never write into foreign AIGIT_DIR"
    );

    // `on-event` also resolves `<common>/aigit` from cwd instead of blindly reading `AIGIT_DIR`.
    let mut ev_cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    ev_cmd
        .arg("on-event")
        .current_dir(scene.repo.join(".git"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut ev_cmd);
    ev_cmd.env("AIGIT_DIR", &foreign);
    let mut ev_child = ev_cmd.spawn().unwrap();
    let ev_line = json!({"kind": "main_advanced", "data": {"to": "1111111"}}).to_string() + "\n";
    ev_child
        .stdin
        .take()
        .unwrap()
        .write_all(ev_line.as_bytes())
        .unwrap();
    let ev_out = ev_child.wait_with_output().unwrap();
    assert!(ev_out.status.success(), "{ev_out:?}");
    assert!(
        !foreign.join("agent").exists(),
        "on-event must never write into foreign AIGIT_DIR"
    );

    // In a plain git repo without aigit, a leaked AIGIT_DIR must NOT turn it into an aigit repo.
    let plain = scene.root.join("plain-repo");
    fs::create_dir_all(&plain).unwrap();
    scene.git(&plain, &["init", "-q", "-b", "main"]);
    let plain_st = run_with_dir(&plain, &scene.data(), &["--json", "status"]);
    assert!(!plain_st.status.success(), "{plain_st:?}");
    let plain_val: Value = serde_json::from_slice(&plain_st.stdout).unwrap();
    assert_eq!(plain_val["error"], "not_aigit", "{plain_val}");
}

#[test]
fn wake_io_releases_directory_lock_for_concurrent_tell() {
    let scene = Scene::new("wake-lock-free", &["a"]);
    let (code, _token) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);

    // Slow fake agy HTTP server that holds the response until signaled.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (arrived_tx, arrived_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let _ = arrived_tx.send(());
        let _ = release_rx.recv_timeout(Duration::from_secs(5));
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        let _ = stream.flush();
    });

    write_agy_log(&scene, "cli-20261207_120000.log", "sess-slow", port);
    agy_session_start(&scene, "a", "sess-slow");
    assert_eq!(agy_stop(&scene, "a", "sess-slow", true, false), json!({}));

    let scene_ref = &scene;
    std::thread::scope(|s| {
        let waker = s.spawn(move || {
            tell_cmd(
                scene_ref,
                "a",
                &["--key", "k-wake", "--todo", "--text", "slow wake"],
            )
        });
        arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("wake HTTP request must arrive");

        // While host.wake() is blocked in flight, a concurrent tell on the SAME dir
        // must succeed promptly without waiting for wake I/O.
        let started = Instant::now();
        let (c2, t2) = tell_cmd(
            scene_ref,
            "a",
            &[
                "--key",
                "k-concurrent",
                "--path",
                "f.txt",
                "--text",
                "note while waking",
            ],
        );
        let elapsed = started.elapsed();
        assert_eq!(c2, 0, "{t2}");
        assert!(
            elapsed < Duration::from_secs(2),
            "concurrent tell was blocked by wake lock for {elapsed:?}"
        );

        let _ = release_tx.send(());
        let (c1, t1) = waker.join().unwrap();
        assert_eq!(c1, 0, "{t1}");
        assert_eq!(t1["waiting"], false, "{t1}");
    });
    server.join().unwrap();

    // Verify both results persisted cleanly.
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    let held = st["held"].as_array().unwrap();
    assert_eq!(held.len(), 1, "{st}");
    assert_eq!(held[0]["key"], "k-concurrent");
}

#[test]
fn pre_tool_use_short_circuits_without_parsing_payload() {
    let bin = env!("CARGO_BIN_EXE_aigit-agent");
    for (host, expected_stdout) in [
        ("claude", ""),
        ("codex", ""),
        ("agy", "{\"decision\":\"allow\"}\n"),
    ] {
        let mut child = Command::new(bin)
            .args(["hook", host, "PreToolUse"])
            .env_remove("AIGIT_AGENT_LOG")
            .env_remove("AIGIT_AGENT_REPLY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Valid JSON whose fields would fail `host.parse()` (non-string `hook_event_name`
        // and missing `toolCall` for agy) and whose string literal contains tool needles:
        // structural fast-scan short-circuits before `serde_json` / `host.parse()` (L-12).
        let payload = br#"{"hook_event_name":123,"tool_name":"Read","tool_input":{"content":"Bash run_command IsDaemon"}}"#;
        common::write_stdin(&mut child, payload, true);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{host}: {out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected_stdout);
        assert!(
            out.stderr.is_empty(),
            "{host} short-circuit should not parse stdin or log errors: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn dsh_spawn_forwards_stderr_diagnostics() {
    let spawn_js = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hosts/dsh/lib/spawn.js");
    // 1. Spawn error diagnostic goes to stderr without polluting stdout.
    let spawn_err_runner = r#"
import assert from 'node:assert/strict'
import { pathToFileURL } from 'node:url'
const mod = await import(pathToFileURL(process.argv[1]).href)
const reply = await mod.spawnHook(
  { executable: 'definitely-no-such-aigit-agent-bin-xyz' },
  'after-tool',
  { hook: 'after-tool' },
  process.cwd(),
)
assert.deepEqual(reply, { action: 'nothing' })
"#;
    let out = Command::new("node")
        .args(["--input-type=module", "-e", spawn_err_runner])
        .arg(&spawn_js)
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "node stderr check failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("[aigit-dsh] after-tool:"));

    // 2. Child process stderr (e.g. aigit-agent printing a parse error) is forwarded to stderr.
    let child_stderr_runner = r#"
import assert from 'node:assert/strict'
import { pathToFileURL } from 'node:url'
const mod = await import(pathToFileURL(process.argv[1]).href)
const reply = await mod.spawnHook(
  { executable: process.argv[2] },
  'after-tool',
  { hook: 'wrong-hook' },
  process.cwd(),
)
assert.deepEqual(reply, { action: 'nothing' })
"#;
    let out2 = Command::new("node")
        .args(["--input-type=module", "-e", child_stderr_runner])
        .arg(&spawn_js)
        .arg(env!("CARGO_BIN_EXE_aigit-agent"))
        .output()
        .expect("run node with aigit-agent");
    assert!(
        out2.status.success(),
        "node child stderr check failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(out2.stdout.is_empty());
    let stderr2 = String::from_utf8_lossy(&out2.stderr);
    assert!(
        stderr2.contains("[aigit-dsh] after-tool:") && stderr2.contains("aigit-agent:"),
        "expected forwarded child stderr, got: {stderr2:?}"
    );
}
