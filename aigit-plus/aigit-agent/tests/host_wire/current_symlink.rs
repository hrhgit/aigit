//! Registration and session id stay fixed while `current` changes targets.

use super::{Host, Scene, adapter, wait_for, wire::WirePipe};
use aigit_plugin_kit::platform::file_stamp;
use serde_json::json;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::time::Duration;

fn program(scene: &Scene, version: &str) -> PathBuf {
    scene.root.join(version).join("bin/aigit-agent-alpha")
}

fn switch(scene: &Scene, version: &str) {
    let next = scene.root.join("next");
    symlink(version, &next).unwrap();
    fs::rename(next, scene.root.join("current")).unwrap();
}

fn install(scene: &Scene) -> Host<'_> {
    let seed = adapter(&scene.root, "alpha");
    for version in ["v1", "v2"] {
        let bin = program(scene, version);
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::copy(&seed, bin).unwrap();
    }
    switch(scene, "v1");
    Host::with_program(scene, "a", "alpha", program(scene, "current"))
}

fn reopen(host: &Host<'_>, version: &str) {
    let scene = host.scene;
    let old = scene.state("a")["session"].clone();
    let new_stamp = file_stamp(&program(scene, version)).unwrap();
    assert_ne!(old["binding"]["stamp"], json!(new_stamp));
    // A matching path and session id alone cannot transfer the old session.
    host.response(&host.request("turn_end"), false);
    host.quiet("session_end");
    assert!(scene.state("a")["session"]["ended"].is_null());
    host.quiet("session_start");
    let new = &scene.state("a")["session"];
    assert_eq!(new["id"], old["id"]);
    assert!(new["session_gen"].as_u64().unwrap() > old["session_gen"].as_u64().unwrap());
    assert_eq!(new["binding"]["program"], json!(host.program));
    assert_eq!(new["binding"]["stamp"], json!(new_stamp));
}

fn outstanding(host: &Host<'_>) -> WirePipe {
    let mut pipe = WirePipe::start(host, &host.request("turn_end"));
    let msg = pipe.read();
    assert_eq!(msg["ack"], true, "{msg}");
    assert!(
        msg["reply"]["reason"]
            .as_str()
            .unwrap()
            .contains("same text")
    );
    pipe
}

#[test]
fn same_id_reopen_keeps_the_new_receipt_on_upgrade_and_rollback() {
    let scene = Scene::new("wire-current-receipts", &["a"]);
    let host = install(&scene);
    host.quiet("session_start");
    host.send("work", "same text");
    let mut old = outstanding(&host);
    for version in ["v2", "v1"] {
        switch(&scene, version);
        reopen(&host, version);
        let new = outstanding(&host);
        let pending = || host.note_state("work").unwrap()["pending"].clone();
        let active = pending();
        assert!(!active["id"].is_null());
        assert_eq!(old.confirm(true)["confirmed"], false);
        assert!(old.wait_exit(Duration::from_secs(4)));
        assert_eq!(pending(), active);
        old = new;
    }
    assert_eq!(old.confirm(true)["confirmed"], true);
    assert!(old.wait_exit(Duration::from_secs(4)));
    assert!(host.pending("work").is_none());
}

#[test]
fn late_wake_stays_with_the_original_program_and_rollback_does_not_wake_it() {
    let scene = Scene::new("wire-current-wake", &["a"]);
    let host = install(&scene);
    host.idle();
    host.reply("pause", "delivered");
    let v1 = program(&scene, "v1");
    let v2 = program(&scene, "v2");
    // The fake adapter reads its reply through argv[0] after the pause.
    fs::copy(v1.with_extension("0.out"), v2.with_extension("0.out")).unwrap();
    std::thread::scope(|scope| {
        let wake = scope.spawn(|| host.send("work", "same text"));
        wait_for("v1 wake paused", || v1.with_extension("0.ready").is_file());
        switch(&scene, "v2");
        reopen(&host, "v2");
        fs::write(host.program.with_extension("0.go"), b"").unwrap();
        wake.join().unwrap();
    });
    assert!(v1.with_extension("0.in").exists());
    assert!(!v2.with_extension("0.in").exists());
    assert!(scene.state("a")["session"]["woken"].is_null());
    assert_eq!(host.pending("work").unwrap()["text"], "same text");
    let mut receipt = outstanding(&host);
    assert_eq!(receipt.confirm(true)["confirmed"], true);
    assert!(receipt.wait_exit(Duration::from_secs(4)));
    host.quiet("turn_end");
    assert!(!scene.agent_status("a")["idle"].is_null());
    switch(&scene, "v1");
    host.script_reply(1, "", "delivered", "unexpected v1 wake");
    host.send("after-rollback", "v2 only");
    assert!(!host.called(1));
    assert_eq!(scene.state("a")["session"]["woken"]["ok"], false);
    assert_eq!(host.pending("after-rollback").unwrap()["text"], "v2 only");
    reopen(&host, "v1");
    let mut retry = host.confirm_frame(&host.request("turn_end"), "v2 only");
    assert!(retry.wait().unwrap().success());
    assert!(host.pending("after-rollback").is_none());
}
