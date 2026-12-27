//! Recording remains independent of hook state and landing remains a turn action.
use crate::common::{Scene, base, post_tool};
use serde_json::json;
use std::fs;

#[test]
fn turn_end_lands_the_version_already_backfilled_between_hooks() {
    let scene = Scene::new("turn-backfill", &["a"]);
    let dir = scene.dir("a");
    scene.config("aigit.follow", "false");
    scene.session_start("a", "writer");
    scene.edit("a", "writer", "f.txt", "recorded by the hook\n");
    let first = scene.aigit_quiet(&dir, &["status", "--no-plugins"]);
    assert_eq!(first["status"]["versions"], 1, "{first}");

    scene.write("a", "outside", "recorded by the queue\n");
    scene.config("aigit.recordAfter", "0");
    for _ in 0..2 {
        let ran = scene.aigit_quiet(&scene.repo, &["queue", "run"]);
        assert_eq!(ran["ok"], true, "{ran}");
    }
    let second = scene.aigit_quiet(&dir, &["status", "--no-plugins"]);
    assert_eq!(second["status"]["versions"], 2, "{second}");
    assert_eq!(
        second["status"]["version"]["labels"]["recorded-by"],
        "backfill"
    );
    assert!(
        second["status"]["version"]["who"]["agent"].is_null(),
        "{second}"
    );
    let main = scene.git(&dir, &["rev-parse", "refs/aigit/main"]);
    scene.bash("a", "writer", "git status --short");
    let after_tool = scene.aigit_quiet(&dir, &["status", "--no-plugins"]);
    assert_eq!(after_tool["status"]["versions"], 2, "{after_tool}");
    assert_eq!(after_tool["main"], main);
    scene.stop("a", "writer", Some(0), false);

    assert_eq!(
        scene.git(&dir, &["show", "refs/aigit/main:f.txt"]),
        "recorded by the hook"
    );
    assert_eq!(
        scene.git(&dir, &["show", "refs/aigit/main:outside"]),
        "recorded by the queue"
    );
    let who = scene.aigit_quiet(&dir, &["who", "outside"]);
    assert_eq!(who["entries"], json!([]), "{who}");
    let who = scene.aigit_quiet(&dir, &["who", "f.txt"]);
    assert_eq!(who["entries"][0]["session"], "writer", "{who}");
}

#[test]
fn unreadable_hook_state_preserves_the_error_and_records_the_files() {
    for legacy in [true, false] {
        let scene = Scene::new(
            if legacy {
                "backfill-legacy"
            } else {
                "backfill-io"
            },
            &["a"],
        );
        let dir = scene.dir("a");
        scene.config("aigit.follow", "false");
        scene.session_start("a", "writer");
        let path = scene.state_file("a");
        let old = br#"{"format":9}"#;
        if legacy {
            fs::write(&path, old).unwrap();
        } else {
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
        }
        let main = scene.git(&dir, &["rev-parse", "refs/aigit/main"]);
        for (number, moment) in [(1, "PostToolUse"), (2, "Stop")] {
            let written = scene.write("a", "lost.bin", &format!("attempt {number}\n"));
            let event = if moment == "PostToolUse" {
                post_tool(&dir, "writer", "Edit", json!({"file_path": written}))
            } else {
                base(&dir, "writer", moment)
            };
            let result = scene.hook_raw(&event);
            assert!(!result.status.success(), "{result:?}");
            assert!(!result.stderr.is_empty(), "{result:?}");
            let view = scene.aigit_quiet(&dir, &["status", "--no-plugins"]);
            assert_eq!(view["status"]["versions"], number, "{view}");
            let version = &view["status"]["version"];
            assert_eq!(version["who"]["agent"], "claude/writer", "{view}");
            let saved = format!("{}:lost.bin", version["commit"].as_str().unwrap());
            assert_eq!(
                scene.git(&dir, &["show", &saved]),
                format!("attempt {number}")
            );
            assert_eq!(view["main"], main);
        }
        if legacy {
            assert_eq!(fs::read(path).unwrap(), old);
        } else {
            assert!(path.is_dir());
        }
    }
}
