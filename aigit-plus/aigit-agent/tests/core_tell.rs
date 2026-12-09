//! `aigit -C <dir> agent tell` and `aigit agent status`
//! (docs/plus/agent/README.md, "给别的插件用的命令").

mod common;

use common::Scene;
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Stdio};

fn tell_raw(scene: &Scene, dir: &Path, args: &[&str], stdin: Option<&str>) -> (i32, Value) {
    let mut cmd = Command::new(common::bin_dir().join("aigit"));
    cmd.arg("-C")
        .arg(dir)
        .args(["agent", "tell"])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    scene.env(&mut cmd);
    let mut child = cmd.spawn().expect("spawn aigit agent tell");
    if let Some(input) = stdin {
        common::write_stdin(&mut child, input.as_bytes(), true);
    }
    let out = child.wait_with_output().expect("wait aigit agent tell");
    let code = out.status.code().unwrap_or(-1);
    let value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!(
            "aigit -C {} agent tell {args:?}: {}{}",
            dir.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (code, value)
}

fn tell(scene: &Scene, dir: &str, args: &[&str]) -> Value {
    tell_raw(scene, &scene.dir(dir), args, None).1
}

/// The agent in `a` changes src/lib.rs (each time differently).
fn edit_lib(scene: &Scene) -> Value {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    scene.edit("a", "s1", "src/lib.rs", &format!("pub fn x() {{ {n}; }}\n"))
}

#[test]
fn a_note_is_handed_over_once_and_replaced_by_the_same_key() {
    let scene = Scene::new("tell-note", &["a"]);
    let told = tell(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--path",
            "./src/lib.rs",
            "--text",
            "aigit-bigfile：src/lib.rs 快 1000 行了",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");
    assert_eq!(told["waiting"], true);
    assert_eq!(told["todo"], false);
    assert_eq!(told["paths"], json!(["src/lib.rs"]));
    assert!(told.get("interrupt").is_none(), "{told}");
    // Said again before it was handed over: replaced, one message.
    tell(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--path",
            "src/lib.rs",
            "--text",
            "aigit-bigfile：src/lib.rs 有 1200 行了",
        ],
    );
    let held = &scene.agent_status("a")["held"];
    assert_eq!(held.as_array().unwrap().len(), 1, "{held}");
    assert_eq!(held[0]["paths"], json!(["src/lib.rs"]));
    assert_eq!(held[0]["todo"], false);
    assert_eq!(held[0]["reason"], "waiting");
    assert_eq!(held[0]["from"], "tell");
    // Not said on a read; said when the agent changes the file.
    assert!(Scene::said(&scene.read_file("a", "s1", "src/lib.rs")).is_empty());
    let said = Scene::said(&edit_lib(&scene));
    assert_eq!(said, "（aigit 转交）aigit-bigfile：src/lib.rs 有 1200 行了");
    assert!(Scene::said(&edit_lib(&scene)).is_empty(), "once");
    // The same words and paths again are not said again; changed paths or words are.
    let same = tell(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--path",
            "src/lib.rs",
            "--text",
            "aigit-bigfile：src/lib.rs 有 1200 行了",
        ],
    );
    assert_eq!(same["waiting"], false);
    assert!(Scene::said(&edit_lib(&scene)).is_empty());
    // Same text, different paths: treated as changed and handed over again.
    let changed_paths = tell(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--path",
            "src/lib.rs",
            "--path",
            "f.txt",
            "--text",
            "aigit-bigfile：src/lib.rs 有 1200 行了",
        ],
    );
    assert_eq!(changed_paths["waiting"], true, "{changed_paths}");
    assert_eq!(changed_paths["paths"], json!(["f.txt", "src/lib.rs"]));
    assert!(Scene::said(&edit_lib(&scene)).contains("1200"));
    tell(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--path",
            "src/lib.rs",
            "--text",
            "aigit-bigfile：拆好了",
        ],
    );
    assert!(Scene::said(&edit_lib(&scene)).contains("拆好了"));
}

#[test]
fn clear_takes_back_what_was_not_handed_over() {
    let scene = Scene::new("tell-clear", &["a"]);
    tell(
        &scene,
        "a",
        &["--key", "k", "--todo", "--text", "aigit-test：主干坏了"],
    );
    let cleared = tell(&scene, "a", &["--key", "k", "--clear"]);
    assert_eq!(cleared["cleared"], true, "{cleared}");
    assert_eq!(cleared["waiting"], false);
    assert_eq!(cleared["paths"], json!([]));
    assert!(Scene::said(&scene.stop("a", "s1", None, false)).is_empty());
    assert!(
        scene.agent_status("a")["held"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let again = tell(&scene, "a", &["--key", "k", "--clear"]);
    assert_eq!(again["cleared"], false);
}

#[test]
fn a_todo_is_marked_as_aigit_and_keeps_the_turn_going() {
    let scene = Scene::new("tell-todo", &["a"]);
    let told = tell(
        &scene,
        "a",
        &[
            "--key",
            "test",
            "--todo",
            "--text",
            "aigit-test：主干在 abc123 坏了，请修",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");
    assert_eq!(told["todo"], true);
    assert_eq!(told["paths"], json!([]));
    tell(
        &scene,
        "a",
        &[
            "--key",
            "note",
            "--path",
            "f.txt",
            "--text",
            "aigit-bigfile：知道就行",
        ],
    );
    // Untouched, at the end of a turn only the todo is said: it keeps the
    // turn going; the note waits for a change of its file.
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert_eq!(reason, "aigit 转交：aigit-test：主干在 abc123 坏了，请修");
    assert!(Scene::said(&scene.prompt("a", "s1")).is_empty());
    let said = Scene::said(&scene.edit("a", "s1", "f.txt", "changed\n"));
    assert_eq!(said, "（aigit 转交）aigit-bigfile：知道就行");
}

#[test]
fn several_messages_at_once_become_one() {
    let scene = Scene::new("tell-merge", &["a"]);
    tell(
        &scene,
        "a",
        &["--key", "one", "--path", "f.txt", "--text", "第一条"],
    );
    tell(
        &scene,
        "a",
        &[
            "--key",
            "two",
            "--todo",
            "--path",
            "f.txt",
            "--text",
            "第二条",
        ],
    );
    let said = Scene::said(&scene.edit("a", "s1", "f.txt", "changed\n"));
    assert_eq!(said, "aigit 转交：第二条\n（aigit 转交）第一条");
}

#[test]
fn tell_supports_paths_from_stdin_and_subdirectory() {
    let scene = Scene::new("tell-paths-from", &["a"]);
    let sub = scene.dir("a").join("src");
    let (code, told) = tell_raw(
        &scene,
        &sub,
        &[
            "--key",
            "k",
            "--paths-from",
            "-",
            "--path",
            "./g.txt",
            "--text",
            "aigit-bigfile：注意这几个文件",
        ],
        Some("\n./src/lib.rs\n\nf.txt\nsrc/lib.rs\n"),
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(told["ok"], true, "{told}");
    assert_eq!(told["paths"], json!(["f.txt", "g.txt", "src/lib.rs"]));
    let root = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    assert_eq!(told["dir"], root);
    let held = &scene.agent_status("a")["held"];
    assert_eq!(held[0]["dir"], root);
    assert_eq!(held[0]["paths"], json!(["f.txt", "g.txt", "src/lib.rs"]));
}

#[test]
fn tell_refuses_no_paths_note_bad_paths_and_old_flags() {
    let scene = Scene::new("tell-bad", &["a"]);
    // Note without any paths: refused with `no_paths`, exit 1, nothing saved.
    let (code, out) = tell_raw(
        &scene,
        &scene.dir("a"),
        &["--key", "k", "--text", "只有一句话"],
        None,
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["ok"], false);
    assert_eq!(out["error"], "no_paths");
    assert!(out["message"].as_str().unwrap().contains("--path"), "{out}");
    assert!(out["message"].as_str().unwrap().contains("--todo"), "{out}");
    assert!(scene.agent_status("a").is_null(), "nothing saved");

    // Empty `--paths-from -` without `--todo` is also refused with `no_paths`.
    let (code, out) = tell_raw(
        &scene,
        &scene.dir("a"),
        &["--key", "k", "--paths-from", "-", "--text", "只有一句话"],
        Some("\n  \n"),
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["error"], "no_paths");

    // Path with `..` escaping repo or absolute path: `usage`.
    let (code, out) = tell_raw(
        &scene,
        &scene.dir("a"),
        &["--key", "k", "--path", "../outside.rs", "--text", "x"],
        None,
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["error"], "usage");
    let (code, out) = tell_raw(
        &scene,
        &scene.dir("a"),
        &["--key", "k", "--path", "a/../../outside.rs", "--text", "x"],
        None,
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["error"], "usage");
    let (code, out) = tell_raw(
        &scene,
        &scene.dir("a"),
        &["--key", "k", "--path", "/etc/hosts", "--text", "x"],
        None,
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["error"], "usage");

    // Outside an aigit repo: `not_aigit`.
    let (code, out) = tell_raw(
        &scene,
        &scene.home,
        &["--key", "k", "--todo", "--text", "x"],
        None,
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["ok"], false);
    assert_eq!(out["error"], "not_aigit");

    // Missing `--text`/`--clear` or both together: `usage`.
    let (code, out) = tell_raw(&scene, &scene.dir("a"), &["--key", "k"], None);
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["ok"], false);
    assert_eq!(out["error"], "usage");
    let (code, out) = tell_raw(
        &scene,
        &scene.dir("a"),
        &["--key", "k", "--todo", "--text", "x", "--clear"],
        None,
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["ok"], false);
    assert_eq!(out["error"], "usage");

    // Old `--dir` flag is rejected.
    let (code, out) = tell_raw(
        &scene,
        &scene.dir("a"),
        &[
            "--dir",
            scene.dir("a").to_str().unwrap(),
            "--key",
            "k",
            "--todo",
            "--text",
            "x",
        ],
        None,
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["ok"], false);
    assert_eq!(out["error"], "usage");
}

#[test]
fn status_has_fixed_fields_and_a_waiting_alarm() {
    let scene = Scene::new("status", &["a"]);
    scene.config("aigit-agent.alarmAfter", "0");
    tell(
        &scene,
        "a",
        &["--key", "k", "--todo", "--path", "f.txt", "--text", "x"],
    );
    let status = scene.agent_status("a");
    for field in [
        "dir",
        "session",
        "session_ended",
        "last_hook",
        "held",
        "alarms",
        "blocked",
        "main_conflict",
        "landing",
        "recovered",
    ] {
        assert!(status.get(field).is_some(), "{field} in {status}");
    }
    let item = &status["held"][0];
    for field in [
        "dir", "key", "todo", "paths", "text", "reason", "since", "from", "owner",
    ] {
        assert!(item.get(field).is_some(), "{field} in {item}");
    }
    assert_eq!(item["paths"], json!(["f.txt"]));
    assert_eq!(item["reason"], "waiting");
    let kinds: Vec<&str> = status["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["waiting"], "{status}");

    // Top-level `alarms` and `held` align with the shared plugin status contract.
    let full = scene.agent(&scene.repo, &["status", "--json"]);
    assert_eq!(full["ok"], true, "{full}");
    let top_alarms = full["alarms"].as_array().expect("top-level alarms");
    assert_eq!(top_alarms.len(), 1, "{full}");
    assert_eq!(top_alarms[0]["kind"], "waiting", "{full}");
    assert!(top_alarms[0]["text"].is_string(), "{full}");
    assert!(top_alarms[0]["since"].is_u64(), "{full}");
    assert!(top_alarms[0]["dir"].is_string(), "{full}");
    let top_held = full["held"].as_array().expect("top-level held");
    assert_eq!(top_held.len(), 1, "{full}");
    assert_eq!(top_held[0]["key"], "k", "{full}");

    // For people.
    let mut cmd = Command::new(common::bin_dir().join("aigit-agent"));
    cmd.arg("status").current_dir(&scene.repo);
    scene.env(&mut cmd);
    let text = cmd.output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("1 条话没送"), "{text}");

    // install / uninstall output `changed` under `--json`, and `status --json`
    // reports top-level `installed` based on `aigit.onEvent` + `aigit.status`.
    let check = |r: &serde_json::Value, installed: bool, changed: bool| {
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["installed"], installed, "{r}");
        assert_eq!(r["changed"], changed, "{r}");
    };
    assert_eq!(
        scene.agent(&scene.repo, &["status", "--json"])["installed"],
        false
    );
    check(
        &scene.agent(&scene.repo, &["install", "--json"]),
        true,
        true,
    );
    assert_eq!(
        scene.agent(&scene.repo, &["status", "--json"])["installed"],
        true
    );
    check(
        &scene.agent(&scene.repo, &["install", "--json"]),
        true,
        false,
    );
    // Removing only `aigit.status` leaves registration incomplete -> `installed: false`.
    scene.aigit(&scene.repo, &["plugin", "remove", "agent", "--status"]);
    assert_eq!(
        scene.agent(&scene.repo, &["status", "--json"])["installed"],
        false
    );
    check(
        &scene.agent(&scene.repo, &["install", "--json"]),
        true,
        true,
    );
    assert_eq!(
        scene.agent(&scene.repo, &["status", "--json"])["installed"],
        true
    );
    check(
        &scene.agent(&scene.repo, &["uninstall", "--json"]),
        false,
        true,
    );
    assert_eq!(
        scene.agent(&scene.repo, &["status", "--json"])["installed"],
        false
    );
    check(
        &scene.agent(&scene.repo, &["uninstall", "--json"]),
        false,
        false,
    );
}
