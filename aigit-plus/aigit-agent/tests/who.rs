mod common;

use common::Scene;

#[test]
fn who_lists_hook_sessions_and_version_file_objects() {
    let scene = Scene::new("who-history", &["a"]);
    scene.edit("a", "session-one", "src/lib.rs", "pub fn x() { 1; }\n");
    scene.session_start("a", "session-two");
    scene.edit("a", "session-two", "src/lib.rs", "pub fn x() { 2; }\n");

    let answer = scene.aigit(&scene.repo, &["who", "src/lib.rs"]);
    assert_eq!(answer["ok"], true, "{answer}");
    let entries = answer["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 2, "{entries:#?}");
    assert_eq!(entries[0]["session"], "session-one", "{entries:#?}");
    assert_eq!(entries[1]["session"], "session-two", "{entries:#?}");
    assert_ne!(entries[0]["after_version"], entries[1]["after_version"]);
    for entry in entries {
        assert!(entry["before_version"].is_string(), "{entry}");
        assert!(entry["after_version"].is_string(), "{entry}");
        assert!(entry["after_object"].is_string(), "{entry}");
    }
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
