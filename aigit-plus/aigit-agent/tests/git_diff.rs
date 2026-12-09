//! Unified `git diff` (`--no-ext-diff --no-relative -c core.quotePath=false -z`),
//! batched `cat-file --batch` for Markdown headings, `detail.paths` normalization,
//! and catch-up subprocess count bounds.

mod common;

#[cfg(unix)]
use common::post_tool;
use common::{Scene, wait_for};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn collect_trace_git_cmds(trace_dir: &Path) -> Vec<String> {
    let mut gits = Vec::new();
    for entry in fs::read_dir(trace_dir).unwrap().flatten() {
        for line in fs::read_to_string(entry.path()).unwrap_or_default().lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if event["event"] != "start" {
                continue;
            }
            let Some(argv) = event["argv"].as_array() else {
                continue;
            };
            let mut words = argv.iter().skip(1).filter_map(Value::as_str);
            while let Some(word) = words.next() {
                if word == "-C" || word == "-c" {
                    words.next();
                } else if !word.starts_with('-') {
                    gits.push(word.to_string());
                    break;
                }
            }
        }
    }
    gits
}

fn wait_brought(scene: &Scene, dir: &str, file: &str, text: &str) {
    wait_for("main brought in", || {
        scene.status(dir)["caught_up_from"].is_string()
            && fs::read_to_string(scene.dir(dir).join(file))
                .ok()
                .as_deref()
                == Some(text)
    });
}

/// Regression for #11 inconsistency #1: `diff.relative = true` and `diff.external = false`
/// must never corrupt or fail caught-up diffs / line detection.
#[test]
fn caught_up_ignores_diff_relative_and_external_diff_config() {
    let scene = Scene::new("diff-relative", &["a", "b"]);
    scene.config("diff.relative", "true");
    scene.config("diff.external", "false");

    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "src/lib.rs");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() {}\npub fn y() {}\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_brought(&scene, "b", "src/lib.rs", "pub fn x() {}\npub fn y() {}\n");

    let said = Scene::said(&scene.edit(
        "b",
        "sb",
        "src/lib.rs",
        "pub fn x() {}\npub fn y() {}\npub fn z() {}\n",
    ));
    assert!(
        said.contains("`src/lib.rs`（第 2 行） 刚被主干的新内容改过"),
        "caught-up must work with diff.relative=true & diff.external=false: {said}"
    );
}

/// Regression for #11 item 2: catching up 3 Markdown files + 1 text file uses a
/// single `cat-file --batch` call and single `--raw -p` diff (not 1 cat-file per doc
/// or 2 separate diff processes).
#[test]
fn catch_up_batches_markdown_cat_file_and_merges_diff_subprocesses() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let scene = Scene::new("diff-batch-md", &["a", "b"]);
    for (name, title) in [("d1.md", "Alpha"), ("d2.md", "Beta"), ("d3.md", "Gamma")] {
        scene.edit("a", "sa", name, &format!("# {title}\nline1\nline2\n"));
    }
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_brought(&scene, "b", "d3.md", "# Gamma\nline1\nline2\n");

    scene.session_start("b", "sb");
    for f in ["d1.md", "d2.md", "d3.md", "g.txt"] {
        scene.read_file("b", "sb", f);
    }
    // Give `b` its own local change (`before = Some(...)`) so merge-tree + diff + cat-file run.
    scene.edit("b", "sb", "f.txt", "b local\n");

    for (name, title) in [("d1.md", "Alpha"), ("d2.md", "Beta"), ("d3.md", "Gamma")] {
        scene.edit(
            "a",
            "sa",
            name,
            &format!("# {title}\nline1\nline2\nadded by a\n"),
        );
    }
    scene.edit("a", "sa", "g.txt", "g\nadded\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_brought(&scene, "b", "d3.md", "# Gamma\nline1\nline2\nadded by a\n");
    wait_brought(&scene, "b", "g.txt", "g\nadded\n");

    // Warm config cache once before tracing the catch-up refresh.
    let trace = scene.root.join("trace-catchup");
    fs::create_dir_all(&trace).unwrap();
    let payload = json!({
        "session_id": "sb",
        "cwd": scene.dir("b"),
        "hook_event_name": "UserPromptSubmit",
    });
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.args(["hook", "claude", "UserPromptSubmit"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("GIT_TRACE2_EVENT", &trace);
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");

    let gits = collect_trace_git_cmds(&trace);
    let cat_files = gits.iter().filter(|g| g.as_str() == "cat-file").count();
    let diffs = gits.iter().filter(|g| g.as_str() == "diff").count();
    assert_eq!(
        cat_files, 1,
        "3 Markdown files must be read via ONE cat-file --batch, got {gits:?}"
    );
    assert!(
        diffs <= 2,
        "caught-up should run at most 2 diff commands (names + raw-hunks), got {gits:?}"
    );

    // Verify all 3 Markdown headings were still computed accurately.
    let held = &scene.agent_status("b")["held"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(held.contains("「Alpha」"), "{held}");
    assert!(held.contains("「Beta」"), "{held}");
    assert!(held.contains("「Gamma」"), "{held}");
}

/// Regression for #11 inconsistency #5: `detail.paths` containing `./` or `\`
/// from a pre-land hook is normalized on ingest so editing the matching file
/// actually delivers the rejection todo.
#[cfg(unix)]
#[test]
fn rejected_detail_paths_are_normalized_and_deliver_on_edit() {
    let scene = Scene::new("detail-paths-norm", &["a"]);
    scene.pre_land(
        r#"printf '{"decision":"deny","reason":"lint failed","paths":["./src/lib.rs",".\\f.txt"]}\n'"#,
    );

    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 1; }\n");
    scene.git(&scene.dir("a"), &["commit", "-qam", "try land"]);
    scene.bash("a", "sa", "true");

    wait_for("queue rejected with normalized detail.paths", || {
        scene.queue().iter().any(|e| e["state"] == "rejected")
    });

    // Editing `src/lib.rs` must match the normalized `./src/lib.rs` path and deliver.
    let path = scene.write("a", "src/lib.rs", "pub fn x() { 2; }\n");
    let ev = post_tool(&scene.dir("a"), "sa", "Edit", json!({"file_path": path}));
    let out = scene.hook_raw(&ev);
    assert!(out.status.success(), "{out:?}");
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    let said = Scene::said(&reply);
    assert!(
        said.contains("lint failed"),
        "normalized ./src/lib.rs must deliver rejection on Edit of src/lib.rs: {said}"
    );
}
