use super::*;

fn shared() -> Scene {
    let scene = Scene::new("revert-authors", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "alice");
    scene.session_start("a", "bob");
    scene
}

fn land(scene: &Scene, env: &[(&str, &str)]) -> String {
    scene.write("a", "f.txt", "one\nnew\nthree\n");
    let result = scene.aigit_as(&scene.dir("a"), &["land"], env);
    assert_eq!(result["entry"]["state"], "landed", "{result}");
    scene.settle();
    assert_eq!(
        scene.git(&scene.dir("a"), &["rev-parse", "HEAD"]),
        result["entry"]["candidate"]
    );
    result["entry"]["candidate"].as_str().unwrap().to_owned()
}

fn message(scene: &Scene, commit: &str) -> String {
    scene.git(&scene.repo, &["show", "-s", "--format=%B", commit])
}

#[test]
fn bob_touches_first_only_alice_hears_once() {
    let scene = shared();
    let commit = land(&scene, &[("AIGIT_AGENT", "claude/alice")]);
    revert_and_deliver(&scene, &commit, "third party");
    assert!(!Scene::said(&scene.read_file("a", "bob", "f.txt")).contains("被撤回了"));
    assert!(!Scene::said(&scene.stop("a", "bob", Some(0), false)).contains("被撤回了"));
    let heard = Scene::said(&scene.read_file("a", "alice", "f.txt"));
    assert!(
        heard.contains("你落地的") && heard.contains(&commit),
        "{heard}"
    );
    assert!(!Scene::said(&scene.stop("a", "alice", Some(0), false)).contains("被撤回了"));
    assert!(!Scene::said(&scene.read_file("a", "alice", "f.txt")).contains("被撤回了"));
}

#[test]
fn direct_commands_stamp_the_current_session_and_self_revert_is_silent() {
    let scene = shared();
    let env = &[("CLAUDE_CODE_SESSION_ID", "alice")];
    let dir = scene.dir("a");
    scene.write("a", "g.txt", "published\n");
    scene.aigit_as(&dir, &["publish"], env);
    let version = message(&scene, &scene.version("a"));
    assert!(version.contains("Aigit-Agent: claude/alice"), "{version}");
    let commit = land(&scene, env);
    let landed = message(&scene, &commit);
    assert!(landed.contains("Aigit-Agent: claude/alice"), "{landed}");
    let undo = scene.aigit_as(&dir, &["revert", &commit], env);
    assert_eq!(undo["entry"]["state"], "landed", "{undo}");
    let reverted = message(&scene, undo["entry"]["candidate"].as_str().unwrap());
    assert!(reverted.contains("Aigit-Agent: claude/alice"), "{reverted}");
    scene.settle();
    run_plugins(&scene);
    for session in ["bob", "alice"] {
        assert!(!Scene::said(&scene.read_file("a", session, "f.txt")).contains("被撤回了"));
        assert!(!Scene::said(&scene.stop("a", session, Some(0), false)).contains("被撤回了"));
    }
}

#[test]
fn terminal_landing_only_leaves_a_file_note() {
    let scene = shared();
    let commit = land(&scene, &[]);
    assert!(!message(&scene, &commit).contains("Aigit-Agent:"));
    revert_and_deliver(&scene, &commit, "terminal");
    let notes = undelivered(&scene, "a");
    let note = notes
        .iter()
        .find(|n| n["key"].as_str().unwrap().starts_with("reverted:"))
        .unwrap();
    assert_eq!(note["todo"], false, "{note}");
    assert!(!Scene::said(&scene.stop("a", "bob", Some(0), false)).contains("被撤回了"));
    let heard = Scene::said(&scene.read_file("a", "bob", "f.txt"));
    assert!(
        heard.contains("被撤回了") && !heard.contains("你落地的"),
        "{heard}"
    );
    assert!(!Scene::said(&scene.read_file("a", "alice", "f.txt")).contains("被撤回了"));
}

#[test]
fn ambiguous_host_identity_does_not_stamp_a_landing() {
    let scene = shared();
    let commit = land(
        &scene,
        &[
            ("CLAUDE_CODE_SESSION_ID", "alice"),
            ("CODEX_THREAD_ID", "019c0000-0000-7000-8000-000000000002"),
        ],
    );
    assert!(!message(&scene, &commit).contains("Aigit-Agent:"));
}

#[test]
fn identical_session_ids_on_different_hosts_do_not_match() {
    let scene = shared();
    let commit = land(&scene, &[("AIGIT_AGENT", "codex/alice")]);
    revert_and_deliver(&scene, &commit, "other host");
    assert!(!Scene::said(&scene.stop("a", "alice", Some(0), false)).contains("被撤回了"));
    let heard = Scene::said(&scene.read_file("a", "alice", "f.txt"));
    assert!(
        heard.contains(&commit) && !heard.contains("你落地的"),
        "{heard}"
    );
}

#[test]
fn ended_author_still_hears_it_when_back_and_bob_sees_the_file_note() {
    let scene = shared();
    let commit = land(&scene, &[("AIGIT_AGENT", "claude/alice")]);
    scene.session_end("a", "alice");
    revert_and_deliver(&scene, &commit, "ended");
    bob_then_alice(&scene, &commit);
}

fn prompt(scene: &Scene, session: &str) -> String {
    let event = common::base(&scene.dir("a"), session, "UserPromptSubmit");
    Scene::said(&scene.hook(&event))
}

/// Bob learns of it from the file only. Alice hears her own on coming back,
/// without touching the file, and then nothing more.
fn bob_then_alice(scene: &Scene, commit: &str) {
    assert!(!prompt(scene, "bob").contains("被撤回了"));
    assert!(!Scene::said(&scene.stop("a", "bob", Some(0), false)).contains("被撤回了"));
    let heard = Scene::said(&scene.read_file("a", "bob", "f.txt"));
    assert!(
        heard.contains(commit) && !heard.contains("你落地的"),
        "{heard}"
    );
    alice_returns(scene, commit);
}

fn alice_returns(scene: &Scene, commit: &str) {
    assert!(!Scene::said(&scene.session_start("a", "alice")).contains("被撤回了"));
    let heard = prompt(scene, "alice");
    assert!(
        heard.contains("你落地的") && heard.contains(commit),
        "{heard}"
    );
    assert!(!Scene::said(&scene.read_file("a", "alice", "f.txt")).contains("被撤回了"));
    assert!(!prompt(scene, "alice").contains("被撤回了"));
    assert!(!Scene::said(&scene.stop("a", "alice", Some(0), false)).contains("被撤回了"));
}

#[test]
fn author_back_first_hears_it_once_and_leaves_the_file_note() {
    let scene = shared();
    let commit = land(&scene, &[("AIGIT_AGENT", "claude/alice")]);
    scene.session_end("a", "alice");
    scene.session_end("a", "bob");
    revert_and_deliver(&scene, &commit, "both away");
    // Coming and going without a turn neither loses nor repeats it.
    scene.session_start("a", "alice");
    scene.session_end("a", "alice");
    alice_returns(&scene, &commit);
    scene.session_start("a", "bob");
    let heard = Scene::said(&scene.read_file("a", "bob", "f.txt"));
    assert!(
        heard.contains(&commit) && !heard.contains("你落地的"),
        "{heard}"
    );
    assert!(!Scene::said(&scene.read_file("a", "bob", "f.txt")).contains("被撤回了"));
}

#[test]
fn ending_one_of_two_sessions_keeps_its_pending_notice_for_it() {
    let scene = shared();
    let commit = land(&scene, &[("AIGIT_AGENT", "claude/alice")]);
    revert_and_deliver(&scene, &commit, "pending");
    scene.session_end("a", "alice");
    bob_then_alice(&scene, &commit);
}

#[test]
fn terminal_landing_never_wakes_an_idle_session() {
    let scene = Scene::new("anonymous-wake", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let (_, token) = wake_token_raw(&scene, &scene.repo, &["--json"]);
    let token: Value = serde_json::from_str(&token).unwrap();
    let agy = FakeAgy::start(token["token"].as_str().unwrap());
    write_agy_log(&scene, "cli-20261210_100000.log", "idle", agy.port);
    agy_session_start(&scene, "a", "idle");
    agy_stop(&scene, "a", "idle", true, false);
    assert_eq!(scene.state("a")["session"]["idle"]["state"], "idle");
    let commit = land(&scene, &[]);
    revert_and_deliver(&scene, &commit, "terminal");
    scene.drain_plugins();
    assert_eq!(agy.count(), 0);
    assert!(
        undelivered(&scene, "a")
            .iter()
            .any(|n| n["todo"] == false && n["text"].as_str().unwrap_or("").contains(&commit))
    );
}
