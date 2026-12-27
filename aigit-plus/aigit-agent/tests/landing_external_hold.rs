use crate::common::Scene;

#[test]
fn timed_hold_defers_commit_check_and_turn_end_until_released() {
    for trigger in ["commit", "check", "turn-end"] {
        let scene = Scene::new(trigger, &["a", "b"]);
        let a = scene.dir("a");
        scene.aigit_quiet(&a, &["hold", "external-task", "--for", "600"]);
        scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 9; }\n");
        match trigger {
            "commit" => {
                scene.git(&a, &["commit", "-qam", "version nine"]);
                scene.bash("a", "s1", "git commit -am 'version nine'");
            }
            "check" => {
                scene.checked_bash("a", "s1", "cargo test");
            }
            "turn-end" => {
                scene.stop("a", "s1", Some(0), false);
            }
            _ => unreachable!(),
        }
        assert!(scene.queue().is_empty(), "{trigger} queued while held");
        assert_eq!(
            scene.on_main("src/lib.rs").as_deref(),
            Some("pub fn x() {}\n")
        );

        scene.edit("b", "peer", "g.txt", "new peer\n");
        scene.stop("b", "peer", Some(0), false);
        scene.settle();
        assert_eq!(scene.on_main("g.txt").as_deref(), Some("new peer\n"));
        assert_eq!(std::fs::read_to_string(a.join("g.txt")).unwrap(), "g\n");

        scene.aigit_quiet(&a, &["hold", "--release", "external-task"]);
        scene.stop("a", "s1", Some(0), false);
        scene.settle();
        assert_eq!(
            scene.on_main("src/lib.rs").as_deref(),
            Some("pub fn x() { 9; }\n"),
            "{trigger}"
        );
    }
}

#[test]
fn explicit_landing_works_with_an_external_timed_hold() {
    let scene = Scene::new("explicit-external-hold", &["a"]);
    let a = scene.dir("a");
    scene.aigit_quiet(&a, &["hold", "external-task", "--for", "600"]);
    scene.write("a", "g.txt", "explicit\n");
    scene.aigit_quiet(&a, &["land", "-m", "explicit"]);
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("explicit\n"));
}

#[test]
fn agent_keys_and_process_holds_leave_auto_landing_enabled() {
    let scene = Scene::new("excluded-holds", &["a"]);
    let a = scene.dir("a");
    scene.aigit_quiet(
        &a,
        &["hold", "aigit-agent-tool-a0000000000000000", "--for", "600"],
    );
    let gitdir = scene.git(&a, &["rev-parse", "--absolute-git-dir"]);
    let holder = std::path::Path::new(gitdir.trim())
        .join("aigit-hold")
        .join("other-process");
    std::fs::write(&holder, format!("pid:{}", std::process::id())).unwrap();
    assert!(
        scene.aigit(&a, &["hold", "--list"])["holds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hold| hold["pid"] == std::process::id())
    );
    scene.edit("a", "s1", "g.txt", "automatic\n");
    scene.stop("a", "s1", Some(0), false);
    scene.settle();
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("automatic\n"));
}
