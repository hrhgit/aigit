//! `aigit -C <dir> agent tell` and `aigit agent status`
//! (docs/plus/agent/hooks.md, `aigit agent tell`).

use crate::common;

use common::wake::tell_cmd;
use common::{Scene, Sub, tell, undelivered};
use serde_json::{Value, json};
use std::fs;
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

fn tell_value(scene: &Scene, dir: &str, args: &[&str]) -> Value {
    tell_cmd(scene, dir, args).1
}

/// The agent in `a` changes src/lib.rs (each time differently).
fn edit_lib(scene: &Scene) -> Value {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    scene.edit("a", "s1", "src/lib.rs", &format!("pub fn x() {{ {n}; }}\n"))
}

#[test]
fn tell_batch_returns_ordered_independent_receipts_and_keeps_seen_notes() {
    let scene = Scene::new("tell-batch", &["a"]);
    let submit = |items: Value| {
        let data = json!({"protocol":1,"items":items});
        let (status, out) = tell_raw(
            &scene,
            &scene.dir("a"),
            &["--batch", "--json"],
            Some(&data.to_string()),
        );
        assert_eq!(status, 0, "{out}");
        assert_eq!(out["protocol"], 1);
        out["results"].clone()
    };
    let note = json!([
        "--key", "one", "--path", "f.txt", "--to", "s1", "--text", "once"
    ]);
    let two = json!([
        "--key",
        "two",
        "--path",
        "src/lib.rs",
        "--to",
        "s1",
        "--text",
        "later"
    ]);
    let first = submit(json!([
        note,
        ["--key", "invalid", "--to", "s1", "--text", "oops"],
        two
    ]));
    assert_eq!(first[0]["waiting"], true, "{first}");
    assert_eq!(first[1]["error"], "no_paths", "{first}");
    assert_eq!(first[2]["key"], "two", "{first}");
    let state = scene.state_file("a");
    fs::File::options()
        .write(true)
        .open(&state)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let before = fs::metadata(&state).unwrap().modified().unwrap();
    let repeated = submit(json!([note, two]));
    assert_eq!(repeated[1]["waiting"], true);
    assert_eq!(fs::metadata(&state).unwrap().modified().unwrap(), before);
    assert_eq!(
        Scene::said(&scene.read_file("a", "s1", "f.txt")),
        "（aigit 转交）once"
    );
    let second = submit(json!([
        note,
        ["--key", "two", "--checking"],
        ["--key", "two", "--clear"]
    ]));
    assert_eq!(second[0]["waiting"], false, "{second}");
    assert_eq!(second[1]["checking"], true, "{second}");
    assert_eq!(second[2]["cleared"], true, "{second}");
    assert_eq!(scene.agent_status("a")["held"], json!([]));
    let (status, bad) = tell_raw(
        &scene,
        &scene.dir("a"),
        &["--batch"],
        Some(r#"{"protocol":2,"items":[]}"#),
    );
    assert_ne!(status, 0);
    assert_eq!(bad["error"], "protocol");
}

#[test]
fn note_and_tell_address_the_same_pending_item() {
    let scene = Scene::new("note-command", &["a"]);
    let reply = scene.aigit_quiet(
        &scene.dir("a"),
        &[
            "agent", "note", "--key", "k", "--path", "f.txt", "--to", "s1", "--text", "later",
        ],
    );
    assert_eq!(reply["waiting"], true, "{reply}");
    let clear = tell(&scene, "a", &["--key", "k", "--clear"]);
    assert_eq!(clear["cleared"], true, "{clear}");
}

#[test]
fn a_note_is_handed_over_once_and_replaced_by_the_same_key() {
    let scene = Scene::new("tell-note", &["a"]);
    let told = tell_value(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--path",
            "./src/lib.rs",
            "--to",
            "s1",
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
    tell_value(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--path",
            "src/lib.rs",
            "--to",
            "s1",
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
    // A read is enough to deliver the current replacement.
    let said = Scene::said(&scene.read_file("a", "s1", "src/lib.rs"));
    assert_eq!(said, "（aigit 转交）aigit-bigfile：src/lib.rs 有 1200 行了");
    assert!(Scene::said(&edit_lib(&scene)).is_empty());
    assert!(Scene::said(&edit_lib(&scene)).is_empty(), "once");
    // The same words and paths again are not said again; changed paths or words are.
    let same = tell_value(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--path",
            "src/lib.rs",
            "--to",
            "s1",
            "--text",
            "aigit-bigfile：src/lib.rs 有 1200 行了",
        ],
    );
    assert_eq!(same["waiting"], false);
    assert!(Scene::said(&edit_lib(&scene)).is_empty());
    // Same text, different paths: treated as changed and handed over again.
    let changed_paths = tell_value(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--path",
            "src/lib.rs",
            "--path",
            "f.txt",
            "--to",
            "s1",
            "--text",
            "aigit-bigfile：src/lib.rs 有 1200 行了",
        ],
    );
    assert_eq!(changed_paths["waiting"], true, "{changed_paths}");
    assert_eq!(changed_paths["paths"], json!(["f.txt", "src/lib.rs"]));
    assert!(Scene::said(&edit_lib(&scene)).contains("1200"));
    tell_value(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--path",
            "src/lib.rs",
            "--to",
            "s1",
            "--text",
            "aigit-bigfile：拆好了",
        ],
    );
    assert!(Scene::said(&edit_lib(&scene)).contains("拆好了"));
}

#[test]
fn tell_defers_sidecar_recovery_until_it_needs_writers() {
    let scene = Scene::new("tell-light", &["a"]);
    scene.edit("a", "s1", "f.txt", "changed\n");
    let sidecar = scene.state_file("a").with_extension("seen.json");
    let original = fs::read(&sidecar).unwrap();
    let main = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    let note = &[
        "--key",
        "k",
        "--todo",
        "--path",
        "f.txt",
        "--to-responsible",
        "--text",
        "fix",
    ];
    assert_eq!(tell_value(&scene, "a", note)["waiting"], true);
    let todo = &["--key", "t", "--todo", "--to", "s1", "--text", "next"];
    assert_eq!(tell_value(&scene, "a", todo)["waiting"], true);
    assert_eq!(fs::read(&sidecar).unwrap(), original);

    // A full load would mark recovery and delete this file on save.
    fs::write(&sidecar, b"{broken").unwrap();
    let checking = tell_value(&scene, "a", &["--key", "k", "--checking"]);
    assert_eq!(checking["checking"], true, "{checking}");
    let confirmed = tell_value(&scene, "a", &["--key", "k", "--main", &main]);
    assert_eq!(confirmed["confirmed"], true, "{confirmed}");
    assert_eq!(confirmed["paths"], json!(["f.txt"]));
    let clear = tell_value(&scene, "a", &["--key", "k", "--clear", "--path", "f.txt"]);
    assert_eq!(clear["cleared"], true, "{clear}");
    assert_eq!(tell_value(&scene, "a", todo)["waiting"], true);
    assert_eq!(scene.state("a")["recovered"], false);
    assert_eq!(fs::read(&sidecar).unwrap(), b"{broken");

    assert_eq!(tell_value(&scene, "a", note)["waiting"], true);
    assert_eq!(scene.state("a")["recovered"], true);
    assert!(!sidecar.exists());
    assert_eq!(common::undelivered(&scene, "a").len(), 2);
}

#[test]
fn tell_loads_seen_before_wake_and_can_retry_on_io_error() {
    use common::wake::{FakeAgy, agy_session_start, agy_stop, wake_token_raw, write_agy_log};

    let scene = Scene::new("tell-wake-seen", &["a"]);
    let (code, token) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);
    let host = FakeAgy::start(token);
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-tell", host.port);
    agy_session_start(&scene, "a", "sess-tell");
    agy_stop(&scene, "a", "sess-tell", true, false);

    let path = scene.state_file("a");
    let sidecar = path.with_extension("seen.json");
    fs::create_dir(&sidecar).unwrap();
    let args = &[
        "--key",
        "k",
        "--todo",
        "--to",
        "sess-tell",
        "--text",
        "wake",
    ];
    let mut state = scene.state("a");
    for stirred in [Value::Null, json!(1)] {
        state["inbox"]["stirred"] = stirred;
        let before = serde_json::to_vec(&state).unwrap();
        fs::write(&path, &before).unwrap();
        let (code, failed) = tell_cmd(&scene, "a", args);
        assert_eq!(code, 1, "{failed}");
        assert_eq!(failed["error"], "state");
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(host.count(), 0);
    }

    fs::remove_dir(&sidecar).unwrap();
    let (code, told) = tell_cmd(&scene, "a", args);
    assert_eq!(code, 0, "{told}");
    assert_eq!(told["waiting"], false, "{told}");
    assert_eq!(host.count(), 1);
    assert!(scene.state("a")["inbox"]["stirred"].is_null());
}

#[test]
fn clear_takes_back_what_was_not_handed_over() {
    let scene = Scene::new("tell-clear", &["a"]);
    tell_value(
        &scene,
        "a",
        &[
            "--key",
            "k",
            "--todo",
            "--to",
            "s1",
            "--text",
            "aigit-test：主干坏了",
        ],
    );
    let cleared = tell_value(&scene, "a", &["--key", "k", "--clear"]);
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
    let again = tell_value(&scene, "a", &["--key", "k", "--clear"]);
    assert_eq!(again["cleared"], false);
}

#[test]
fn a_todo_is_marked_as_aigit_and_keeps_the_turn_going() {
    let scene = Scene::new("tell-todo", &["a"]);
    let told = tell_value(
        &scene,
        "a",
        &[
            "--key",
            "test",
            "--todo",
            "--to",
            "s1",
            "--text",
            "aigit-test：主干在 abc123 坏了，请修",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");
    assert_eq!(told["todo"], true);
    assert_eq!(told["paths"], json!([]));
    tell_value(
        &scene,
        "a",
        &[
            "--key",
            "note",
            "--path",
            "f.txt",
            "--to",
            "s1",
            "--text",
            "aigit-bigfile：知道就行",
        ],
    );
    // Both addressed items are handed over together exactly once.
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert_eq!(
        reason,
        "aigit 转交：aigit-test：主干在 abc123 坏了，请修\n（aigit 转交）aigit-bigfile：知道就行"
    );
    assert!(Scene::said(&scene.prompt("a", "s1")).is_empty());
    let said = Scene::said(&scene.edit("a", "s1", "f.txt", "changed\n"));
    assert!(said.is_empty(), "{said}");
}

#[test]
fn several_messages_at_once_become_one() {
    let scene = Scene::new("tell-merge", &["a"]);
    tell_value(
        &scene,
        "a",
        &[
            "--key",
            "one",
            "--path",
            "f.txt",
            "--to",
            "s1",
            "--text",
            "第一条",
        ],
    );
    tell_value(
        &scene,
        "a",
        &[
            "--key",
            "two",
            "--todo",
            "--path",
            "f.txt",
            "--to",
            "s1",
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
            "--to",
            "s1",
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
        &["--key", "k", "--to", "s1", "--text", "只有一句话"],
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
        &[
            "--key",
            "k",
            "--paths-from",
            "-",
            "--to",
            "s1",
            "--text",
            "只有一句话",
        ],
        Some("\n  \n"),
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["error"], "no_paths");

    // Path with `..` escaping repo or absolute path: `usage`.
    let (code, out) = tell_raw(
        &scene,
        &scene.dir("a"),
        &[
            "--key",
            "k",
            "--path",
            "../outside.rs",
            "--to",
            "s1",
            "--text",
            "x",
        ],
        None,
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["error"], "usage");
    let (code, out) = tell_raw(
        &scene,
        &scene.dir("a"),
        &[
            "--key",
            "k",
            "--path",
            "a/../../outside.rs",
            "--to",
            "s1",
            "--text",
            "x",
        ],
        None,
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["error"], "usage");
    let (code, out) = tell_raw(
        &scene,
        &scene.dir("a"),
        &[
            "--key",
            "k",
            "--path",
            "/etc/hosts",
            "--to",
            "s1",
            "--text",
            "x",
        ],
        None,
    );
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["error"], "usage");

    // Outside an aigit repo: `not_aigit`.
    let (code, out) = tell_raw(
        &scene,
        &scene.home,
        &["--key", "k", "--todo", "--to", "s1", "--text", "x"],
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
        &[
            "--key", "k", "--todo", "--to", "s1", "--text", "x", "--clear",
        ],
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
            "--to",
            "s1",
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
    tell_value(
        &scene,
        "a",
        &[
            "--key", "k", "--todo", "--path", "f.txt", "--to", "s1", "--text", "x",
        ],
    );
    let status = scene.agent_status("a");
    for field in [
        "dir",
        "agent",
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
        "dir", "key", "todo", "paths", "text", "reason", "since", "from", "to",
    ] {
        assert!(item.get(field).is_some(), "{field} in {item}");
    }
    assert_eq!(item["paths"], json!(["f.txt"]));
    assert_eq!(item["to"], json!({"mode":"ids","ids":["s1"]}));
    assert!(item.get("owner").is_none(), "{item}");
    assert_eq!(item["reason"], "waiting");
    assert_eq!(common::alarm_kinds(&scene, "a"), ["waiting"]);

    let full = scene.agent(&scene.repo, &["status", "--json"]);
    assert_eq!(full["ok"], true, "{full}");
    let top_alarms = full["alarms"].as_array().expect("top-level alarms");
    assert_eq!(top_alarms.len(), 1, "{full}");
    assert_eq!(top_alarms[0]["kind"], "waiting", "{full}");
    assert!(top_alarms[0]["text"].is_string() && top_alarms[0]["since"].is_u64());
    assert!(top_alarms[0]["dir"].is_string());
    assert_eq!(full["held"].as_array().unwrap().len(), 1);
    assert_eq!(full["held"][0]["key"], "k");

    let mut cmd = Command::new(common::bin_dir().join("aigit-agent"));
    cmd.arg("status").current_dir(&scene.repo);
    scene.env(&mut cmd);
    let text = String::from_utf8_lossy(&cmd.output().unwrap().stdout).into_owned();
    assert!(text.contains("1 条话没送"), "{text}");
}

#[test]
fn install_and_uninstall_report_changed_and_status_tracks_installed() {
    let scene = Scene::new("status-install", &["a"]);
    let check = |r: &Value, installed: bool, changed: bool| {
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

#[test]
fn group_is_listed_in_real_tell_reply_even_without_template() {
    let scene = Scene::new("group-check", &["a"]);
    scene.session_start("a", "root");
    tell(
        &scene,
        "a",
        &[
            "--key",
            "batch",
            "--path",
            "f.txt",
            "--path",
            "g.txt",
            "--to",
            "root",
            "--text",
            "check the interface",
        ],
    );
    let text = Scene::said(&scene.read_file("a", "root", "g.txt"));
    assert!(
        text.contains("check the interface") && text.contains("f.txt") && text.contains("g.txt"),
        "{text}"
    );
    assert!(Scene::said(&scene.edit("a", "root", "f.txt", "saved\n")).is_empty());
    assert_eq!(
        fs::read_to_string(scene.dir("a").join("f.txt")).unwrap(),
        "saved\n"
    );
}

#[test]
fn explicit_session_address_matches_own_read() {
    let scene = Scene::new("id-check", &["a"]);
    scene.session_start("a", "root");
    tell(
        &scene,
        "a",
        &[
            "--key",
            "id",
            "--path",
            "f.txt",
            "--to",
            "root",
            "--text",
            "session-only",
        ],
    );
    assert!(
        Scene::said(&scene.sub_read(
            "a",
            "root",
            Sub {
                id: "worker",
                parent: None,
            },
            "f.txt",
        ))
        .is_empty()
    );
    let text = Scene::said(&scene.read_file("a", "root", "f.txt"));
    assert!(
        text.contains("session-only"),
        "actual reply={text:?}, pending={:?}",
        undelivered(&scene, "a")
    );
    assert!(Scene::said(&scene.read_file("a", "root", "f.txt")).is_empty());
}

#[test]
fn each_explicit_recipient_gets_one_whole_message() {
    let scene = Scene::new("address-check", &["a"]);
    scene.session_start("a", "root");
    let w = Sub {
        id: "first",
        parent: None,
    };
    let x = Sub {
        id: "second",
        parent: Some("first"),
    };
    tell(
        &scene,
        "a",
        &[
            "--key",
            "multi",
            "--path",
            "f.txt",
            "--path",
            "g.txt",
            "--to",
            "first",
            "--to",
            "second",
            "--text",
            "both should see",
        ],
    );
    assert!(Scene::said(&scene.sub_read("a", "root", w, "f.txt")).contains("both should see"));
    assert!(Scene::said(&scene.sub_edit("a", "root", w, "g.txt", "file\n")).is_empty());
    assert_eq!(undelivered(&scene, "a").len(), 1);
    assert!(Scene::said(&scene.sub_read("a", "root", x, "g.txt")).contains("both should see"));
    assert!(undelivered(&scene, "a").is_empty());
}

#[test]
fn new_writer_routes_use_active_addresses_and_confirmed_content_only() {
    let scene = Scene::new("writer-routing", &["a"]);
    let dir = scene.dir("a");
    let who = |target: &str| {
        let (_, value) = tell_raw(
            &scene,
            &dir,
            &[
                "--key", "x", target, "--path", "f.txt", "--text", "see file",
            ],
            None,
        );
        value
    };
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "owner edit");
    assert_eq!(who("--to-writers")["to"], json!(["s1"]));
    scene.session_end("a", "s1");
    assert_eq!(who("--to-responsible")["error"], "no_recipient");
    scene.session_start("a", "s2");
    assert_eq!(who("--to-writers")["error"], "no_recipient");
    scene.session_start("a", "s1");
    assert_eq!(who("--to-writers")["to"], json!(["s1"]));

    scene.write("a", "f.txt", "inferred edit");
    scene.bash("a", "s1", "generate");
    assert_eq!(who("--to-writers")["error"], "no_recipient");
    scene.session_end("a", "s1");
    scene.session_start("a", "s1");
    assert_eq!(who("--to-writers")["error"], "no_recipient");
    scene.edit("a", "s1", "f.txt", "observed again");
    scene.session_end("a", "s1");
    scene.write("a", "f.txt", "external edit");
    scene.aigit(&dir, &["publish"]);
    scene.session_start("a", "s1");
    assert_eq!(who("--to-writers")["error"], "no_recipient");
}
