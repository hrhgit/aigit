use crate::common;

use common::{Scene, post_tool};
use serde_json::json;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

fn only_log_dir(scene: &Scene) -> PathBuf {
    let dirs = fs::read_dir(scene.data().join("agent/who"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(dirs.len(), 1, "{dirs:?}");
    assert!(dirs[0].is_dir());
    dirs[0].clone()
}

#[test]
fn settings_probe_does_not_log_a_path_error_but_a_normal_who_does() {
    let scene = Scene::new("who-probe", &[]);
    let settings = aigit_plugin_kit::testing::build_bin(
        &common::bin_dir().join("aigit-agent"),
        "aigit-setup",
        "aigit-settings",
    );
    let common_dir = scene.repo.join(".git");
    let mut cmd = std::process::Command::new(settings);
    cmd.current_dir(&common_dir).arg("--json");
    scene.env(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let rows = || aigit_plugin_kit::log::read(&common_dir);
    assert!(
        !rows().iter().any(|r| r.program == "aigit-who"),
        "{:?}",
        rows()
    );
    let error = scene.aigit(&common_dir, &["who", "settings"]);
    assert_eq!(error["error"], "path");
    assert!(
        rows()
            .iter()
            .any(|r| r.program == "aigit-who" && r.code.as_deref() == Some("path"))
    );
}

#[test]
fn who_lists_hook_sessions_and_version_file_objects() {
    let scene = Scene::new("who-history", &["a"]);
    scene.edit("a", "session-one", "src/lib.rs", "pub fn x() { 1; }\n");
    scene.edit("a", "session-one", "src/lib.rs", "pub fn x() { 1; }\n");
    scene.session_start("a", "session-two");
    scene.edit("a", "session-two", "src/lib.rs", "pub fn x() { 2; }\n");

    let answer = scene.aigit(&scene.repo, &["who", "src/lib.rs"]);
    assert_eq!(answer["ok"], true, "{answer}");
    let entries = answer["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 3, "{entries:#?}");
    assert_eq!(entries[0]["session"], "session-one", "{entries:#?}");
    assert_eq!(entries[1]["session"], "session-one", "{entries:#?}");
    assert_eq!(entries[2]["session"], "session-two", "{entries:#?}");
    assert_eq!(entries[0]["after_version"], entries[1]["before_version"]);
    assert_eq!(entries[1]["before_version"], entries[1]["after_version"]);
    assert_eq!(entries[0]["after_object"], entries[1]["before_object"]);
    assert_eq!(entries[1]["before_object"], entries[1]["after_object"]);
    assert_eq!(entries[0]["after_mode"], entries[1]["after_mode"]);
    assert_ne!(entries[1]["after_version"], entries[2]["after_version"]);
    for entry in entries {
        assert_eq!(entry["path_source"], "tool_report", "{entry}");
        assert!(entry["after_mode"].is_string(), "{entry}");
        assert!(entry["before_version"].is_string(), "{entry}");
        assert!(entry["after_version"].is_string(), "{entry}");
        assert!(entry["before_object"].is_string(), "{entry}");
        assert!(entry["after_object"].is_string(), "{entry}");
    }
    let through_agent = scene.aigit(&scene.repo, &["agent", "who", "src/lib.rs"]);
    assert_eq!(through_agent["entries"], answer["entries"]);
}

#[test]
fn who_keeps_both_writers_when_the_first_snapshot_includes_both_edits() {
    let scene = Scene::new("who-shared-version", &["a"]);
    let dir = scene.dir("a");
    let edits = [("f.txt", "writer-f"), ("g.txt", "writer-g")];
    // Both writes finish before either tool reports. The first publish sees both.
    for (path, actor) in edits {
        scene.write("a", path, actor);
    }
    for (path, actor) in edits {
        let mut report = post_tool(&dir, "parent", "Edit", json!({"file_path": dir.join(path)}));
        report["agent_id"] = json!(actor);
        scene.hook(&report);
    }

    let [first, second] = edits.map(|(path, actor)| {
        let answer = scene.aigit(&scene.repo, &["who", path]);
        let rows = answer["entries"].as_array().expect("entries");
        assert_eq!(rows.len(), 1, "{answer}");
        let row = &rows[0];
        assert_eq!(row["session"], "parent", "{row}");
        assert_eq!(row["actor"], actor, "{row}");
        assert_eq!(row["path_source"], "tool_report", "{row}");
        let version = row["after_version"].as_str().expect("version");
        let object = scene.git(&dir, &["rev-parse", &format!("{version}:{path}")]);
        assert_eq!(row["after_object"], object, "{row}");
        assert!(row["after_mode"].is_string(), "{row}");
        version.to_owned()
    });
    assert_eq!(first, second);
}

#[test]
fn who_records_deleted_files_without_a_new_object_id() {
    let scene = Scene::new("who-delete", &["a"]);
    scene.edit("a", "session-delete", "src/lib.rs", "pub fn x() { 1; }\n");
    std::fs::remove_file(scene.dir("a").join("src/lib.rs")).unwrap();
    scene.bash("a", "session-delete", "rm src/lib.rs");

    let answer = scene.aigit(&scene.repo, &["who", "src/lib.rs"]);
    assert_eq!(answer["ok"], true, "{answer}");
    let entries = answer["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 2, "{entries:#?}");
    assert!(entries[1]["before_object"].is_string(), "{entries:#?}");
    assert!(entries[1]["after_object"].is_null(), "{entries:#?}");
    assert_eq!(entries[1]["path_source"], "version_diff", "{entries:#?}");
}

#[test]
fn who_collects_records_from_other_work_directories() {
    let scene = Scene::new("who-multi-dir", &["a", "b"]);
    scene.edit("a", "session-a", "src/lib.rs", "pub fn x() { 1; }\n");
    scene.edit("b", "session-b", "src/lib.rs", "pub fn x() { 2; }\n");

    let answer = scene.aigit(&scene.repo, &["who", "src/lib.rs"]);
    assert_eq!(answer["ok"], true, "{answer}");
    let entries = answer["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 2, "{entries:#?}");
    assert_eq!(entries[0]["session"], "session-a", "{entries:#?}");
    assert_eq!(entries[1]["session"], "session-b", "{entries:#?}");
    assert_eq!(
        entries[0]["workdir"],
        scene
            .dir("a")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(
        entries[1]["workdir"],
        scene
            .dir("b")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .as_ref()
    );
}

#[test]
fn who_accepts_absolute_paths_and_returns_an_empty_history() {
    let scene = Scene::new("who-empty", &["a"]);
    let answer = scene.aigit(
        &scene.repo,
        &["who", scene.repo.join("src/lib.rs").to_str().unwrap()],
    );
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["entries"], serde_json::json!([]));
}

#[test]
fn one_tool_groups_paths_and_who_filters_collisions() {
    let scene = Scene::new("who-shards", &["a"]);
    // The first two paths share shard 3a. The third belongs to 3f.
    let files = ["src/lib.rs", "src/file447.rs", "f.txt"];
    for path in files {
        scene.write("a", path, "changed\n");
    }
    scene.bash("a", "multi", "generate files");
    let dir = only_log_dir(&scene);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    let shared = fs::read_to_string(dir.join("3a.jsonl")).unwrap();
    assert_eq!(shared.lines().count(), 2);
    let mut at = None;
    for path in files {
        let answer = scene.aigit(&scene.dir("a"), &["who", path]);
        let rows = answer["entries"].as_array().expect("entries");
        assert_eq!(rows.len(), 1, "{answer}");
        assert_eq!(rows[0]["path"], path);
        assert_eq!(rows[0]["session"], "multi");
        let time = rows[0]["at"].as_u64().unwrap();
        assert_eq!(*at.get_or_insert(time), time);
    }
    // A query must not even open a different shard.
    fs::remove_file(dir.join("3f.jsonl")).unwrap();
    fs::create_dir(dir.join("3f.jsonl")).unwrap();
    let answer = scene.aigit(&scene.repo, &["who", "src/lib.rs"]);
    assert_eq!(answer["entries"].as_array().unwrap().len(), 1, "{answer}");
}

#[test]
fn who_reads_only_complete_lines_and_recovers_after_interrupted_append() {
    let scene = Scene::new("who-interrupted", &["a"]);
    scene.edit("a", "writer", "f.txt", "first\n");
    let path = only_log_dir(&scene).join("3f.jsonl");
    let mut writer = fs::OpenOptions::new().append(true).open(&path).unwrap();
    // Even valid JSON is invisible until the writer finishes the line.
    writer
        .write_all(br#"{"path":"f.txt","session":"pending"}"#)
        .unwrap();
    let answer = scene.aigit(&scene.repo, &["who", "f.txt"]);
    assert_eq!(answer["entries"].as_array().unwrap().len(), 1, "{answer}");
    writer
        .write_all(b"\n{\"path\":\"f.txt\",\"session\":\"\xe4")
        .unwrap();
    drop(writer);
    let answer = scene.aigit(&scene.repo, &["who", "f.txt"]);
    assert_eq!(answer["entries"].as_array().unwrap().len(), 2, "{answer}");
    scene.edit("a", "writer", "f.txt", "second\n");
    let answer = scene.aigit(&scene.repo, &["who", "f.txt"]);
    let rows = answer["entries"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{answer}");
    assert_eq!(rows[0]["session"], "pending");
    assert_eq!(rows[1]["after_object"], rows[2]["before_object"]);
    assert!(rows[2]["after_object"].is_string());
}

#[test]
fn concurrent_hooks_keep_complete_histories_while_who_reads() {
    let scene = Scene::new("who-concurrent", &["a", "b"]);
    let paths = ["src/lib.rs", "src/file447.rs"]; // Same shard in each directory.
    let dirs = ["a", "b"];
    let rounds = 4;
    let check = |path: &str| {
        let answer = scene.aigit(&scene.repo, &["who", path]);
        let rows = answer["entries"].as_array().expect("entries");
        for row in rows {
            assert_eq!(row["path"], path);
            assert!(row["after_version"].is_string(), "{row}");
        }
        dirs.map(|dir| rows.iter().filter(|row| row["session"] == dir).count())
    };
    for i in 0..rounds {
        // A full snapshot can pick up both files at once. Use shell hooks so
        // both paths in that snapshot are reported, whichever hook runs first.
        for dir in dirs {
            for path in paths {
                scene.write(dir, path, &format!("{dir}-{path}-{i}\n"));
            }
        }
        let start = std::sync::Barrier::new(dirs.len() * paths.len() + 1);
        std::thread::scope(|scope| {
            for dir in dirs {
                for path in paths {
                    let (scene, start) = (&scene, &start);
                    scope.spawn(move || {
                        start.wait();
                        scene.bash(dir, dir, &format!("generate {path}"));
                    });
                }
            }
            start.wait();
            for count in check(paths[0]) {
                assert!(count == i || count == i + 1);
            }
        });
        for path in paths {
            assert_eq!(check(path), [i + 1; 2]);
        }
    }
}

#[test]
fn who_rejects_unsharded_history_without_modifying_it() {
    let scene = Scene::new("who-unsharded", &[]);
    let root = scene.data().join("agent/who");
    fs::create_dir_all(&root).unwrap();
    let old = root.join("0123456789abcdef.jsonl");
    let original = b"{\"path\":\"f.txt\"}\n";
    fs::write(&old, original).unwrap();
    let answer = scene.aigit(&scene.repo, &["who", "f.txt"]);
    assert_eq!(answer["error"], "format", "{answer}");
    assert_eq!(fs::read(old).unwrap(), original);
}
