//! Independent integration counterexamples for per-directory follow progress
//! and parallel `aigit.followCommand` callback lock isolation
//! (`docs/plan-local/follow/README.md`, `scheduling.md`, `implementation.md`).
//!
//! 1. While workdir A is paused inside a real `followCommand` barrier, idle
//!    workdir B must independently catch up to two consecutive landings; once
//!    A's barrier is released, A catches up to the latest main.
//! 2. When two `followCommand` callbacks run concurrently inside one
//!    `aigit queue run` process, each callback exports only its own
//!    `aigit-work.lock` in `AIGIT_LOCKS` and never inherits its sibling
//!    workdir's lock.
mod common;

use common::{Lab, write_exec};
use serde_json::Value;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const START_TIMEOUT: Duration = Duration::from_secs(20);
const FOLLOW_TIMEOUT: Duration = Duration::from_secs(15);
const LAND_TIMEOUT: Duration = Duration::from_secs(15);
const RUNNER_TIMEOUT: Duration = Duration::from_secs(60);

/// Ensures a paused `followCommand` barrier is released even when an assertion
/// panics inside a scoped thread.
struct ReleaseGate<'a>(&'a Path);

impl Drop for ReleaseGate<'_> {
    fn drop(&mut self) {
        let _ = fs::write(self.0.join("go"), "");
    }
}

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn gitdir_of(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"]))
}

fn work_json(lab: &Lab, dir: &Path) -> Value {
    let text = fs::read_to_string(gitdir_of(lab, dir).join("aigit-work.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn canonical_path(path: &Path) -> PathBuf {
    let resolved: std::io::Result<PathBuf> = fs::canonicalize(path).or_else(|_| {
        let abs = std::path::absolute(path)?;
        let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
            return Ok(abs);
        };
        match fs::canonicalize(parent) {
            Ok(dir) => Ok(dir.join(name)),
            Err(_) => Ok(abs),
        }
    });
    resolved.unwrap_or_else(|_| path.to_path_buf())
}

fn path_lock_free(path: &Path) -> bool {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .or_else(|_| fs::File::open(path));
    file.map_or(true, |f| f.try_lock().is_ok())
}

fn read_json(path: &Path) -> Value {
    let raw =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("missing {}: {e}", path.display()));
    serde_json::from_str(raw.trim()).unwrap_or_else(|e| panic!("bad json `{raw}`: {e}"))
}

fn read_calls(gate: &Path) -> Vec<Value> {
    let text = fs::read_to_string(gate.join("calls")).unwrap_or_default();
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("bad call `{line}`: {e}")))
        .collect()
}

fn exported_lock_paths(raw: &str) -> Vec<PathBuf> {
    serde_json::from_str::<Vec<Value>>(raw.trim())
        .unwrap_or_else(|e| panic!("bad AIGIT_LOCKS `{raw}`: {e}"))
        .into_iter()
        .filter_map(|item| item["path"].as_str().map(|p| canonical_path(Path::new(p))))
        .collect()
}

fn work_lock_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|p| p.file_name() == Some(OsStr::new("aigit-work.lock")))
        .cloned()
        .collect()
}

/// Poll until `done()` returns true within `limit`, reporting diagnostic state
/// on timeout instead of hanging.
fn wait_bounded(
    limit: Duration,
    what: &str,
    mut done: impl FnMut() -> bool,
    mut describe: impl FnMut() -> String,
) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < limit,
            "timed out after {limit:?} waiting for {what}; state: {}",
            describe()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Wait for `done()` while `gate`'s paused `followCommand` has not returned.
fn wait_before_returned(
    limit: Duration,
    gate: &Path,
    what: &str,
    mut done: impl FnMut() -> bool,
    mut describe: impl FnMut() -> String,
) {
    let start = Instant::now();
    while !done() {
        assert!(
            !gate.join("returned").exists(),
            "{what}: followCommand returned before condition became true; state: {}",
            describe()
        );
        assert!(
            start.elapsed() < limit,
            "timed out after {limit:?} waiting for {what}; state: {}",
            describe()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !gate.join("returned").exists(),
        "{what}: followCommand returned before condition became true; state: {}",
        describe()
    );
}

/// Configure a real `aigit.followCommand` on `dir` backed by a file barrier at
/// `gate`. On its first call only, it runs `before_wait`, signals `started`,
/// waits for `go`, runs `after_wait`, and marks `returned`; every call writes
/// all requested `paths` from `tree` per `docs/plugins/follow.md`.
fn install_barrier_follow(lab: &Lab, dir: &Path, gate: &Path, before_wait: &str, after_wait: &str) {
    fs::create_dir_all(gate).unwrap();
    fs::write(gate.join("hold"), "").unwrap();
    let script = format!(
        r#"#!/bin/sh
g='{gate}'
input=$(cat)
printf '%s\n' "$input" >> "$g/calls"
if [ -e "$g/hold" ]; then
  rm -f "$g/hold"
  {before_wait}
  : > "$g/started"
  i=0
  while [ ! -e "$g/go" ] && [ $i -lt 3000 ]; do sleep 0.02; i=$((i+1)); done
  {after_wait}
  : > "$g/returned"
fi
tree=$(printf '%s' "$input" | sed -n 's/.*"tree":"\([0-9a-f]*\)".*/\1/p')
paths=$(printf '%s' "$input" | sed -n 's/.*"paths":\[\([^]]*\)\].*/\1/p' | tr ',' ' ' | tr -d '"')
put() {{
  if git cat-file -e "$tree:$1" 2>/dev/null; then
    mkdir -p "$(dirname "$1")" && git show "$tree:$1" > "$1"
  else
    rm -f "$1"
  fi
}}
for p in $paths; do
  put "$p" || exit 1
done
echo '{{"ok":true}}'
"#,
        gate = gate.display(),
        before_wait = before_wait,
        after_wait = after_wait,
    );
    let program = gate.join("follow.sh");
    write_exec(&program, &script);
    lab.git(
        &lab.repo(),
        &["config", "extensions.worktreeConfig", "true"],
    );
    let line = format!("'{}'", program.display());
    lab.git(dir, &["config", "--worktree", "aigit.followCommand", &line]);
}

/// Trigger a checkless direct landing from `dir`, asserting it completes while
/// `gate`'s `followCommand` is still paused, and return the new main commit.
fn land_wave_while_paused(
    lab: &Lab,
    dir: &Path,
    gate: &Path,
    file: &str,
    content: &str,
    prev_main: &str,
    label: &str,
) -> String {
    lab.write(dir, file, content);
    let run = lab.run_timeout(dir, &["land", "--no-wait"], &[], None, LAND_TIMEOUT);
    assert!(
        !gate.join("returned").exists(),
        "{label}: land only finished after A's followCommand returned"
    );
    assert_eq!(run.code, 0, "{label}: land failed: {} {}", run.out, run.err);
    assert_eq!(
        run.json["entry"]["state"], "landed",
        "{label}: expected immediate checkless landing: {}",
        run.out
    );
    let main = lab.main();
    assert_ne!(main, prev_main, "{label}: main did not advance");
    main
}

fn assert_caught_up(lab: &Lab, dir: &Path, branch: &str, target: &str, own_file: &str, own: &str) {
    assert_eq!(head(lab, dir), target);
    assert_eq!(lab.git(dir, &["rev-parse", branch]), target);
    assert_eq!(lab.read(dir, "wave1.txt"), "wave-1\n");
    assert_eq!(lab.read(dir, "wave2.txt"), "wave-2\n");
    assert_eq!(lab.read(dir, "wave3.txt"), "wave-3\n");
    assert_eq!(lab.read(dir, own_file), own);
    assert_eq!(lab.status(dir), format!("?? {own_file}"));
    assert!(work_json(lab, dir).get("following").is_none());
    assert!(lab.quiet(dir, &["status"])["catch_up_error"].is_null());
}

struct WaveExpect<'a> {
    target: &'a str,
    file: &'a str,
    content: &'a str,
    label: &'a str,
}

fn wait_b_wave(lab: &Lab, w_a: &Path, w_b: &Path, gate_a: &Path, m0: &str, wave: &WaveExpect<'_>) {
    let label = wave.label;
    wait_before_returned(
        FOLLOW_TIMEOUT,
        gate_a,
        &format!("B to catch up to {label} while A is blocked"),
        || {
            head(lab, w_b) == wave.target
                && lab.git(w_b, &["rev-parse", "aigit/b"]) == wave.target
                && lab.read(w_b, wave.file) == wave.content
        },
        || {
            format!(
                "b_head={}, expected_{label}={}, a_head={}, returned={}",
                head(lab, w_b),
                wave.target,
                head(lab, w_a),
                gate_a.join("returned").exists()
            )
        },
    );
    assert_eq!(head(lab, w_a), m0, "A must remain at M0 after {label}");
}

#[test]
fn a_stuck_in_follow_command_lets_b_catch_up_two_landings_then_a_catches_up() {
    let lab = Lab::new("follow-barrier-b-two");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.followTimeout", "60"]);
    let (w_a, w_b) = (lab.connect("a"), lab.connect("b"));
    let (w_c1, w_c2, w_c3) = (lab.connect("c1"), lab.connect("c2"), lab.connect("c3"));
    lab.settle();

    lab.write(&w_a, "a-own.txt", "keep-a\n");
    lab.write(&w_b, "b-own.txt", "keep-b\n");
    let m0 = lab.main();
    let gate_a = lab.root.join("gate-a");
    install_barrier_follow(&lab, &w_a, &gate_a, "", "");

    // Wave 1 pins A inside its real `followCommand` barrier.
    lab.write(&w_c1, "wave1.txt", "wave-1\n");
    let r1 = lab.quiet(&w_c1, &["land", "--no-wait"]);
    assert_eq!(r1["entry"]["state"], "landed", "{r1}");
    let m1 = lab.main();
    assert_ne!(m1, m0);

    let (m2, m3) = std::thread::scope(|s| {
        let runner =
            s.spawn(|| lab.run_timeout(&repo, &["queue", "run"], &[], None, RUNNER_TIMEOUT));
        let release_a = ReleaseGate(&gate_a);

        wait_bounded(
            START_TIMEOUT,
            "A's followCommand to enter barrier",
            || gate_a.join("started").exists(),
            || {
                format!(
                    "a_head={}, b_head={}, main={}",
                    head(&lab, &w_a),
                    head(&lab, &w_b),
                    lab.main()
                )
            },
        );
        assert!(!gate_a.join("returned").exists());
        assert_eq!(head(&lab, &w_a), m0, "A must still be at M0 while paused");

        // Strictly while A is blocked, land wave 2 then wave 3 and wait for B each time.
        let m2 = land_wave_while_paused(&lab, &w_c2, &gate_a, "wave2.txt", "wave-2\n", &m1, "m2");
        wait_b_wave(
            &lab,
            &w_a,
            &w_b,
            &gate_a,
            &m0,
            &WaveExpect {
                target: &m2,
                file: "wave2.txt",
                content: "wave-2\n",
                label: "wave 2",
            },
        );
        let m3 = land_wave_while_paused(&lab, &w_c3, &gate_a, "wave3.txt", "wave-3\n", &m2, "m3");
        wait_b_wave(
            &lab,
            &w_a,
            &w_b,
            &gate_a,
            &m0,
            &WaveExpect {
                target: &m3,
                file: "wave3.txt",
                content: "wave-3\n",
                label: "wave 3",
            },
        );
        assert!(!gate_a.join("returned").exists());

        drop(release_a);
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        (m2, m3)
    });

    assert_ne!(m2, m3);
    // After release, A automatically catches up to M3 without manual `sync`.
    wait_bounded(
        FOLLOW_TIMEOUT,
        "A to catch up to M3 after barrier release",
        || head(&lab, &w_a) == m3 && lab.read(&w_a, "wave3.txt") == "wave-3\n",
        || {
            format!(
                "a_head={}, expected_m3={m3}, calls={}",
                head(&lab, &w_a),
                read_calls(&gate_a).len()
            )
        },
    );
    lab.settle();

    assert_eq!(lab.main(), m3);
    assert_eq!(lab.branch_main(), m3);
    assert_eq!(lab.commits_on_main(), 4);
    assert_caught_up(&lab, &w_a, "aigit/a", &m3, "a-own.txt", "keep-a\n");
    assert_caught_up(&lab, &w_b, "aigit/b", &m3, "b-own.txt", "keep-b\n");
    let calls = read_calls(&gate_a);
    assert!(
        calls.len() >= 2,
        "expected A followCommand >=2 calls: {calls:?}"
    );
    assert_eq!(calls[0]["new_main"], m1.as_str(), "{calls:?}");
    assert_eq!(calls.last().unwrap()["new_main"], m3.as_str(), "{calls:?}");
}

struct CallbackSide<'a> {
    label: &'a str,
    dir: &'a Path,
    branch: &'a str,
    gate: &'a Path,
    own_lock: &'a Path,
    exported_locks: &'a [PathBuf],
}

fn assert_parallel_lock_probes(
    lab: &Lab,
    side_a: &CallbackSide<'_>,
    side_b: &CallbackSide<'_>,
    m1: &str,
) {
    for side in [side_a, side_b] {
        assert_eq!(
            work_lock_paths(side.exported_locks),
            vec![side.own_lock.to_path_buf()],
            "{} callback must export only its own aigit-work.lock (no sibling lock): {:?}",
            side.label,
            side.exported_locks
        );
        let self_pub = read_json(&side.gate.join("self_pub.json"));
        assert_eq!(
            self_pub["error"], "nested",
            "{} self publish must fail fast with nested: {self_pub}",
            side.label
        );
        assert!(
            self_pub["message"]
                .as_str()
                .unwrap_or("")
                .contains("aigit-work.lock"),
            "{} self publish nested message must name aigit-work.lock: {self_pub}",
            side.label
        );
        assert_eq!(head(lab, side.dir), m1);
        assert_eq!(lab.git(side.dir, &["rev-parse", side.branch]), m1);
        assert_eq!(lab.read(side.dir, "shared.txt"), "from-c\n");
        assert_eq!(lab.status(side.dir), "");
        assert!(work_json(lab, side.dir).get("following").is_none());
        assert!(lab.quiet(side.dir, &["status"])["catch_up_error"].is_null());
    }

    let sibling_pub = read_json(&side_b.gate.join("sibling_pub.json"));
    assert_eq!(
        sibling_pub["ok"], true,
        "B callback calling publish on finished sibling A must succeed (not nested): {sibling_pub}"
    );
}

#[test]
fn parallel_follow_callbacks_do_not_inherit_sibling_workdir_lock() {
    let lab = Lab::new("follow-parallel-locks");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.followTimeout", "60"]);
    let (w_a, w_b, w_c) = (lab.connect("a"), lab.connect("b"), lab.connect("c"));
    lab.settle();

    let (a_gitdir, b_gitdir) = (gitdir_of(&lab, &w_a), gitdir_of(&lab, &w_b));
    let a_lock = canonical_path(&a_gitdir.join("aigit-work.lock"));
    let b_lock = canonical_path(&b_gitdir.join("aigit-work.lock"));
    assert_ne!(a_lock, b_lock);

    let (gate_a, gate_b) = (lab.root.join("gate-a"), lab.root.join("gate-b"));
    let probe_own = |dir: &Path| {
        format!(
            "printf '%s' \"${{AIGIT_LOCKS:-}}\" > \"$g/locks.tmp\"\n  \
             mv \"$g/locks.tmp\" \"$g/locks\"\n  \
             AIGIT_NO_RUNNER=1 \"$AIGIT_EXE\" -C '{}' --json publish > \"$g/self_pub.json\" 2>&1 || true",
            dir.display()
        )
    };
    let probe_sibling_a = format!(
        "AIGIT_NO_RUNNER=1 \"$AIGIT_EXE\" -C '{}' --json publish > \"$g/sibling_pub.json\" 2>&1 || true",
        w_a.display()
    );
    install_barrier_follow(&lab, &w_a, &gate_a, &probe_own(&w_a), "");
    install_barrier_follow(&lab, &w_b, &gate_b, &probe_own(&w_b), &probe_sibling_a);

    lab.write(&w_c, "shared.txt", "from-c\n");
    let r1 = lab.quiet(&w_c, &["land", "--no-wait"]);
    assert_eq!(r1["entry"]["state"], "landed", "{r1}");
    let m1 = lab.main();

    // Run a single `queue run` process (`AIGIT_NO_RUNNER=1`) so both callbacks
    // execute concurrently inside the same process.
    let (a_locks, b_locks) = std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run_timeout(
                &repo,
                &["queue", "run"],
                &[("AIGIT_NO_RUNNER", "1")],
                None,
                RUNNER_TIMEOUT,
            )
        });
        // Drop order unwinds A first, then B, so neither hangs on panic.
        let release_b = ReleaseGate(&gate_b);
        let release_a = ReleaseGate(&gate_a);

        // Two-sided rendezvous: both callbacks must be live at the same time.
        wait_bounded(
            FOLLOW_TIMEOUT,
            "both A and B followCommand callbacks to run concurrently in one queue run",
            || gate_a.join("started").exists() && gate_b.join("started").exists(),
            || {
                format!(
                    "a_started={}, b_started={}, a_returned={}, b_returned={}",
                    gate_a.join("started").exists(),
                    gate_b.join("started").exists(),
                    gate_a.join("returned").exists(),
                    gate_b.join("returned").exists(),
                )
            },
        );
        assert!(!gate_a.join("returned").exists());
        assert!(!gate_b.join("returned").exists());

        let a_locks = exported_lock_paths(&fs::read_to_string(gate_a.join("locks")).unwrap());
        let b_locks = exported_lock_paths(&fs::read_to_string(gate_b.join("locks")).unwrap());

        // Release A first and wait for A to finish and drop its workdir lock
        // while B's callback is still paused.
        drop(release_a);
        wait_before_returned(
            FOLLOW_TIMEOUT,
            &gate_b,
            "A to finish catching up and release its workdir lock while B is paused",
            || head(&lab, &w_a) == m1 && path_lock_free(&a_gitdir.join("aigit-work.lock")),
            || {
                format!(
                    "a_head={}, expected_m1={m1}, a_lock_free={}",
                    head(&lab, &w_a),
                    path_lock_free(&a_gitdir.join("aigit-work.lock"))
                )
            },
        );

        // Release B: its `after_wait` probes `aigit -C <w_a> publish` before exiting.
        drop(release_b);
        let r = runner.join().unwrap();
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        (a_locks, b_locks)
    });

    assert_parallel_lock_probes(
        &lab,
        &CallbackSide {
            label: "A",
            dir: &w_a,
            branch: "aigit/a",
            gate: &gate_a,
            own_lock: &a_lock,
            exported_locks: &a_locks,
        },
        &CallbackSide {
            label: "B",
            dir: &w_b,
            branch: "aigit/b",
            gate: &gate_b,
            own_lock: &b_lock,
            exported_locks: &b_locks,
        },
        &m1,
    );
    lab.settle();
}
