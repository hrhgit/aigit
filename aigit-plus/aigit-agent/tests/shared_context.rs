//! Integration regression tests for `aigit -C <dir> agent context`.
//!
//! Runs the real `aigit` binary dispatching to the same-build `aigit-agent`
//! plugin across temporary repositories and work directories.

use crate::common;

use common::{Scene, bin_dir};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Barrier;
use std::thread;

fn new_scene(label: &str, dirs: &[&str]) -> Scene {
    let scene = Scene::new(label, dirs);
    // Explicitly pin the plugin binary so `aigit agent context` always invokes
    // the `aigit-agent` built alongside this test binary.
    scene.config(
        "aigit.agent.program",
        aigit_test_kit::cargo_bin!("aigit-agent"),
    );
    scene
}

fn context(scene: &Scene, dir: &Path, args: &[&str], author: Option<&str>) -> Value {
    let aigit = bin_dir().join(format!("aigit{}", std::env::consts::EXE_SUFFIX));
    let mut cmd = Command::new(aigit);
    cmd.arg("-C")
        .arg(dir)
        .args(["agent", "context"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    if let Some(name) = author {
        cmd.env("AIGIT_AGENT", name);
    }
    let out = cmd.output().expect("run aigit agent context");
    let value: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!(
            "aigit -C {} agent context {args:?} (status={}): stdout={} stderr={}",
            dir.display(),
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    assert!(out.status.code().is_some(), "{out:?}");
    assert_eq!(value["ok"], out.status.success(), "{value}");
    assert_eq!(value["ok"], value.get("error").is_none(), "{value}");
    if out.status.success() {
        assert_eq!(value["scope"], "center", "{value}");
    }
    value
}

fn context_file(scene: &Scene) -> PathBuf {
    scene.data().join("agent").join("shared-context.json")
}

#[test]
fn same_center_two_workdirs_write_read_and_clear() {
    let scene = new_scene("shared-ctx-rw", &["a", "b"]);
    let a = scene.dir("a");
    let b = scene.dir("b");

    let init = context(&scene, &a, &[], None);
    assert_eq!(init["seq"], 0);
    assert!(init["entries"].as_object().unwrap().is_empty());

    for (from, to, author, text, seq) in [
        (&a, &b, "agent-a", "from a", 1),
        (&b, &a, "agent-b", "from b", 2),
    ] {
        let set = context(
            &scene,
            from,
            &["--key", "plan", "--text", text],
            Some(author),
        );
        assert_eq!(set["key"], "plan");
        assert_eq!(set["seq"], seq);
        let shown = context(&scene, to, &["--show"], None);
        assert_eq!(shown["seq"], seq);
        let entry = &shown["entries"]["plan"];
        assert_eq!(entry["text"], text);
        assert_eq!(entry["seq"], seq);
        assert_eq!(entry["author"], author);
        assert_eq!(
            fs::canonicalize(shown["path"].as_str().unwrap()).unwrap(),
            fs::canonicalize(context_file(&scene)).unwrap()
        );
    }

    let stale = context(&scene, &a, &["--key=plan", "--clear", "--expect=1"], None);
    assert_eq!(stale["error"], "stale");
    assert_eq!(stale["data"]["actual"], 2);
    let cleared = context(&scene, &b, &["--key=plan", "--clear", "--expect=2"], None);
    assert_eq!(cleared["key"], "plan");
    assert_eq!(cleared["cleared"], true);
    assert_eq!(cleared["seq"], 3);
    let again = context(&scene, &a, &["--key", "plan", "--clear"], None);
    assert_eq!(again["cleared"], false);
    assert_eq!(again.get("seq"), Some(&Value::Null));
    for dir in [&a, &b] {
        let shown = context(&scene, dir, &[], None);
        assert_eq!(shown["seq"], 3);
        assert!(shown["entries"].as_object().unwrap().is_empty());
    }
}

#[test]
fn separate_centers_are_isolated() {
    let first = new_scene("shared-ctx-iso-1", &["a"]);
    let second = new_scene("shared-ctx-iso-2", &["a"]);
    for (scene, text) in [(&first, "center-1"), (&second, "center-2")] {
        let set = context(
            scene,
            &scene.dir("a"),
            &["--key=shared", "--text", text],
            None,
        );
        assert_eq!(set["seq"], 1);
    }
    let read = |s: &Scene| context(s, &s.dir("a"), &[], None);
    let a = read(&first);
    let b = read(&second);
    assert_ne!(a["path"], b["path"]);
    assert_eq!(a["entries"]["shared"]["text"], "center-1");
    assert_eq!(b["entries"]["shared"]["text"], "center-2");
    let clear = context(&first, &first.dir("a"), &["--key=shared", "--clear"], None);
    assert_eq!(clear["cleared"], true);
    assert_eq!(read(&second), b);
}

/// Launch independent CLI processes from both worktrees at the same barrier.
fn race(n: usize, run: impl Fn(usize) -> Value + Sync) -> Vec<Value> {
    let barrier = Barrier::new(n);
    thread::scope(|scope| {
        let handles: Vec<_> = (0..n)
            .map(|i| {
                let (start, run) = (&barrier, &run);
                scope.spawn(move || {
                    start.wait();
                    run(i)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    })
}

#[test]
fn concurrent_writes_to_different_keys_preserve_all() {
    const WORKERS: usize = 8;
    let scene = new_scene("shared-ctx-par", &["a", "b"]);
    let dirs = [scene.dir("a"), scene.dir("b")];
    let outcomes = race(WORKERS, |i| {
        context(
            &scene,
            &dirs[i % 2],
            &["--key", &format!("k{i}"), "--text", &format!("val-{i}")],
            None,
        )
    });
    let seqs: BTreeSet<_> = outcomes
        .iter()
        .map(|v| v["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, (1..=WORKERS as u64).collect());
    for dir in &dirs {
        let shown = context(&scene, dir, &["--show"], None);
        assert_eq!(shown["seq"], WORKERS);
        let entries = shown["entries"].as_object().unwrap();
        assert_eq!(entries.len(), WORKERS);
        for i in 0..WORKERS {
            assert_eq!(entries[&format!("k{i}")]["text"], format!("val-{i}"));
        }
    }
}

#[test]
fn concurrent_same_key_same_expect_one_wins_other_stale() {
    let scene = new_scene("shared-ctx-expect-race", &["a", "b"]);
    let dirs = [scene.dir("a"), scene.dir("b")];
    for (expected, values) in [(0, ["create-a", "create-b"]), (1, ["update-a", "update-b"])] {
        let outcomes = race(2, |i| {
            context(
                &scene,
                &dirs[i],
                &[
                    "--key=plan",
                    "--text",
                    values[i],
                    "--expect",
                    &expected.to_string(),
                ],
                None,
            )
        });
        let winner = outcomes
            .iter()
            .position(|v| v["ok"] == true)
            .expect("neither write succeeded");
        assert_eq!(outcomes[winner]["seq"], expected + 1);
        let loser = &outcomes[1 - winner];
        assert_eq!(loser["error"], "stale", "{outcomes:?}");
        assert_eq!(loser["data"]["actual"], expected + 1);
        let shown = context(&scene, &dirs[1 - winner], &[], None);
        assert_eq!(shown["entries"]["plan"]["seq"], expected + 1);
        assert_eq!(shown["entries"]["plan"]["text"], values[winner]);
    }
}

#[test]
fn corrupt_file_fails_read_and_write_without_modifying_original() {
    let scene = new_scene("shared-ctx-corrupt", &["a", "b"]);
    let a = scene.dir("a");
    let b = scene.dir("b");
    let path = context_file(&scene);
    fs::create_dir_all(path.parent().unwrap()).unwrap();

    for raw in [
        b"{not valid json\n".as_slice(),
        b"{\"format\":99,\"next_seq\":1,\"entries\":{}}\n".as_slice(),
    ] {
        fs::write(&path, raw).unwrap();

        for (dir, args) in [
            (&a, &["--show"][..]),
            (&b, &["--key=k", "--text=v"]),
            (&a, &["--key=k", "--clear"]),
        ] {
            let err = context(&scene, dir, args, None);
            assert_eq!(err["error"], "corrupt", "{err}");
            assert_eq!(fs::read(&path).unwrap(), raw);
        }
    }
}
