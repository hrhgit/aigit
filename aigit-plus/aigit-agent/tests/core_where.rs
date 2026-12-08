//! Which work directory a hook call is about (docs/plus/agent/README.md,
//! "接进宿主"): the one holding the files the call names, else the session's.

mod common;

use common::{Scene, post_tool};
use serde_json::json;

#[test]
fn a_file_written_in_another_work_directory_is_recorded_there() {
    let scene = Scene::new("where-file", &["a", "b"]);
    scene.session_start("a", "sa");
    // A subagent of a's session writes b's file by its absolute path.
    let path = scene.write("b", "g.txt", "from a's session\n");
    scene.hook(&post_tool(
        &scene.dir("a"),
        "sa",
        "Edit",
        json!({"file_path": path}),
    ));
    let b = scene.status("b");
    assert!(b["status"]["version"].is_object(), "{b}");
    assert_eq!(scene.state("b")["last_files"], json!(["g.txt"]));
    assert!(scene.status("a")["status"]["version"].is_null());
    // A relative path is the session's directory's.
    scene.write("a", "f.txt", "a\n");
    scene.hook(&post_tool(
        &scene.dir("a"),
        "sa",
        "Edit",
        json!({"file_path": "f.txt"}),
    ));
    assert_eq!(scene.state("a")["last_files"], json!(["f.txt"]));
}

#[test]
fn a_call_with_no_path_or_a_path_elsewhere_is_the_sessions_directory() {
    let scene = Scene::new("where-cwd", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.write("a", "f.txt", "by a command\n");
    scene.bash("a", "sa", "echo x > f.txt");
    assert!(scene.status("a")["status"]["version"].is_object());
    // A file in no directory of a repository using aigit.
    let outside = scene.root.join("outside.txt");
    std::fs::write(&outside, "x\n").unwrap();
    scene.write("a", "g.txt", "and g\n");
    let before = scene.state("a")["version_seq"].clone();
    let payload = post_tool(
        &scene.dir("a"),
        "sa",
        "Write",
        json!({"file_path": outside}),
    );
    scene.hook(&payload);
    assert_eq!(
        scene.state("a")["version_seq"],
        before,
        "nothing of a's written"
    );
    assert!(scene.status("b")["status"]["version"].is_null());
}
