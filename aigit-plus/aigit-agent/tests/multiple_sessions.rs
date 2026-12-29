use crate::common::{Scene, Sub, base, hold_keys, tell};
use serde_json::json;

#[test]
fn alternating_edits_are_immediate_and_share_one_landing() {
    let s = Scene::new("alternating", &["a"]);
    s.session_start("a", "one");
    s.session_start("a", "two");
    s.edit("a", "one", "f.txt", "half");
    let first = s.version("a");
    assert_eq!(
        s.aigit(&s.repo, &["who", "f.txt"])["entries"][0]["session"],
        "one"
    );
    s.edit("a", "two", "g.txt", "two");
    assert_ne!(first, s.version("a"));
    s.stop("a", "two", Some(0), false);
    assert!(s.queue().is_empty());
    s.edit("a", "one", "f.txt", "done");
    s.stop("a", "one", Some(0), false);
    s.settle();
    assert_eq!(s.on_main("f.txt").as_deref(), Some("done"));
    assert_eq!(s.on_main("g.txt").as_deref(), Some("two"));
    assert_eq!(s.queue().len(), 1);
}

#[test]
fn stop_and_git_commit_wait_for_another_writer() {
    let s = Scene::new("wait-writer", &["a"]);
    s.session_start("a", "writer");
    s.edit("a", "writer", "f.txt", "half");
    s.session_start("a", "peer");
    s.stop("a", "peer", Some(0), false);
    s.settle();
    assert_ne!(s.on_main("f.txt").as_deref(), Some("half"));
    s.git(&s.dir("a"), &["commit", "-am", "peer"]);
    s.bash("a", "peer", "git commit -am peer");
    s.settle();
    assert!(s.queue().is_empty());
    s.stop("a", "peer", Some(0), false);
    s.edit("a", "writer", "f.txt", "done");
    s.stop("a", "writer", Some(0), false);
    s.settle();
    assert_eq!(s.on_main("f.txt").as_deref(), Some("done"));
}

#[test]
fn compact_resume_end_and_same_tool_ids_leave_other_session_intact() {
    let s = Scene::new("compact", &["a"]);
    s.session_start("a", "first");
    s.pre_bash("a", "first", "same", "build");
    let first = hold_keys(&s, "a");
    let welcome = Scene::said(&s.session_start("a", "second"));
    assert_eq!(hold_keys(&s, "a"), first);
    assert!(
        welcome.contains("first") && welcome.contains("aigit connect"),
        "{welcome}"
    );
    s.pre_bash("a", "second", "same", "build");
    for source in ["compact", "resume"] {
        let mut p = base(&s.dir("a"), "first", "SessionStart");
        p["source"] = json!(source);
        assert!(!Scene::said(&s.hook(&p)).contains("aigit connect"));
        assert_eq!(hold_keys(&s, "a").len(), 2);
    }
    s.session_end("a", "second");
    assert_eq!(hold_keys(&s, "a"), first);
    s.edit("a", "first", "g.txt", "after");
    s.stop("a", "first", Some(0), false);
    s.settle();
    assert_eq!(s.on_main("g.txt").as_deref(), Some("after"));
}

#[test]
fn ending_last_starter_does_not_disable_previous_writer() {
    let s = Scene::new("still-active", &["a"]);
    s.session_start("a", "first");
    s.session_start("a", "second");
    s.session_end("a", "second");
    s.pre_bash("a", "first", "cmd", "build");
    assert_eq!(hold_keys(&s, "a").len(), 1);
    s.edit("a", "first", "f.txt", "after");
    assert_eq!(s.status("a")["status"]["versions"], 1);
}

#[test]
fn same_file_last_writer_receives_one_todo() {
    let s = Scene::new("same-path", &["a"]);
    s.session_start("a", "first");
    s.edit("a", "first", "f.txt", "first");
    s.session_start("a", "second");
    s.edit("a", "second", "f.txt", "second");
    tell(
        &s,
        "a",
        &[
            "--todo",
            "--key",
            "fix",
            "--path",
            "f.txt",
            "--to-responsible",
            "--text",
            "fix-this",
        ],
    );
    assert!(!Scene::said(&s.read("a", "first")).contains("fix-this"));
    assert!(Scene::said(&s.read("a", "second")).contains("fix-this"));
    let rows = s.aigit(&s.repo, &["who", "f.txt"]);
    assert_eq!(rows["entries"][0]["session"], "first");
    assert_eq!(rows["entries"][1]["session"], "second");
}

#[test]
fn child_writer_and_cross_host_reader() {
    let s = Scene::new("child-peer", &["a"]);
    s.session_start("a", "parent");
    let sub = Sub {
        id: "sub",
        parent: None,
    };
    s.sub_edit("a", "parent", sub, "f.txt", "child");
    s.host_reply("codex", &base(&s.dir("a"), "other", "SessionStart"));
    s.host_reply("codex", &base(&s.dir("a"), "other", "Stop"));
    assert!(s.queue().is_empty());
    s.read("a", "parent");
    s.sub_stop("a", "parent", sub, false);
    s.settle();
    assert_eq!(s.on_main("f.txt").as_deref(), Some("child"));
}

#[test]
fn a_killed_writer_expires_and_a_read_only_peer_never_blocks() {
    let s = Scene::new("writer-expiry", &["a"]);
    s.config("aigit-agent.foregroundHold", "600");
    s.session_start("a", "lost");
    s.edit("a", "lost", "f.txt", "lost");
    s.session_start("a", "reader");
    s.read("a", "reader");
    s.session_start("a", "live");
    s.stop("a", "live", Some(0), false);
    assert!(s.queue().is_empty());
    // Simulate a host killed without SessionEnd. Advance just its saved deadline.
    let mut state = s.state("a");
    state["session"]["writing"][""] = json!(0);
    std::fs::write(s.state_file("a"), serde_json::to_vec(&state).unwrap()).unwrap();
    s.edit("a", "live", "f.txt", "finished");
    s.stop("a", "live", Some(0), false);
    s.settle();
    assert_eq!(s.on_main("f.txt").as_deref(), Some("finished"));
}

#[test]
fn pending_receipt_is_preserved_when_peer_starts_and_confirms_only_its_own_note() {
    use crate::wire::{Host, read_json, send_ack};
    let s = Scene::new("two-acks", &["a"]);
    let host = Host::new(&s, "a", "alpha");
    host.response(&host.request_for("session_start", "one"), true);
    host.send("a", "one only");
    let mut one = host.start(&host.request_for("turn_end", "one"));
    assert_eq!(read_json(&mut one)["ack"], true);
    host.response(&host.request_for("session_start", "two"), true);
    host.send("b", "two only");
    let mut two = host.start(&host.request_for("turn_end", "two"));
    assert_eq!(read_json(&mut two)["ack"], true);
    assert_eq!(send_ack(&mut one, 1, true)["confirmed"], true);
    assert!(one.wait().unwrap().success());
    assert!(host.pending("a").is_none());
    assert!(host.pending("b").is_some());
    assert_eq!(send_ack(&mut two, 1, true)["confirmed"], true);
    assert!(two.wait().unwrap().success());
    assert!(host.pending("b").is_none());
}

#[test]
fn rejection_goes_to_one_contributor_even_when_reader_stops_last() {
    let s = Scene::new("shared-rejection", &["a"]);
    s.pre_land("echo 'fix-the-file' >&2; exit 1");
    s.session_start("a", "writer");
    s.session_start("a", "reader");
    s.edit("a", "writer", "f.txt", "bad");
    let reader = s.stop("a", "reader", Some(0), false);
    assert!(!Scene::said(&reader).contains("fix-the-file"));
    assert!(s.queue().is_empty());
    let writer = s.stop("a", "writer", Some(0), false);
    assert!(Scene::said(&writer).contains("fix-the-file"), "{writer}");
    let reader = s.stop("a", "reader", Some(0), false);
    assert!(!Scene::said(&reader).contains("fix-the-file"));
}
