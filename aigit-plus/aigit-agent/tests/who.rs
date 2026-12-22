mod common;

use common::Scene;

#[test]
fn who_lists_hook_sessions_and_version_file_objects() {
    let scene = Scene::new("who-history", &["a"]);
    scene.edit("a", "session-one", "src/lib.rs", "pub fn x() { 1; }\n");
    scene.edit("a", "session-one", "src/lib.rs", "pub fn x() { 1; }\n");
    let unchanged = scene.aigit(&scene.repo, &["who", "src/lib.rs"]);
    assert_eq!(
        unchanged["entries"].as_array().unwrap().len(),
        1,
        "{unchanged}"
    );
    scene.session_start("a", "session-two");
    scene.edit("a", "session-two", "src/lib.rs", "pub fn x() { 2; }\n");

    let answer = scene.aigit(&scene.repo, &["who", "src/lib.rs"]);
    assert_eq!(answer["ok"], true, "{answer}");
    let entries = answer["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 2, "{entries:#?}");
    assert_eq!(entries[0]["session"], "session-one", "{entries:#?}");
    assert_eq!(entries[1]["session"], "session-two", "{entries:#?}");
    assert_eq!(entries[0]["path_source"], "tool_report", "{entries:#?}");
    assert_ne!(entries[0]["after_version"], entries[1]["after_version"]);
    for entry in entries {
        assert!(entry["before_version"].is_string(), "{entry}");
        assert!(entry["after_version"].is_string(), "{entry}");
        assert!(entry["before_object"].is_string(), "{entry}");
        assert!(entry["after_object"].is_string(), "{entry}");
    }
    let through_agent = scene.aigit(&scene.repo, &["agent", "who", "src/lib.rs"]);
    assert_eq!(through_agent["entries"], answer["entries"]);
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
