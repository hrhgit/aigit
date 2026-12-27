//! Registration and session id stay fixed while `current` symlink upgrades/rolls back.

use super::{Host, Scene, adapter, wait_for, wire::WirePipe};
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
        aigit_plugin_kit::testing::copy_bin(&seed, bin);
    }
    switch(scene, "v1");
    Host::with_program(scene, "a", "alpha", program(scene, "current"))
}

fn reopen(host: &Host<'_>) {
    let scene = host.scene;
    let old = scene.state("a")["session"].clone();
    host.quiet("session_end");
    host.quiet("session_start");
    let new = &scene.state("a")["session"];
    assert_eq!(new["id"], old["id"]);
    assert!(new["session_gen"].as_u64().unwrap() > old["session_gen"].as_u64().unwrap());
    assert_eq!(new["binding"]["version"], 1);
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
        reopen(&host);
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
fn symlink_upgrade_and_rollback_keep_session_and_wake_working_while_isolating_reopen() {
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
        reopen(&host);
        fs::write(host.program.with_extension("0.go"), b"").unwrap();
        wake.join().unwrap();
    });
    // Stale wake reply after an explicit reopen (session_gen bump) is ignored.
    assert!(v1.with_extension("0.in").exists());
    assert!(!v2.with_extension("0.in").exists());
    assert!(scene.state("a")["session"]["woken"].is_null());
    assert_eq!(host.pending("work").unwrap()["text"], "same text");
    let mut receipt = outstanding(&host);
    assert_eq!(receipt.confirm(true)["confirmed"], true);
    assert!(receipt.wait_exit(Duration::from_secs(4)));
    host.quiet("turn_end");
    assert!(!scene.agent_status("a")["idle"].is_null());

    // Rolling back `current -> v1` mid-session keeps protocol v1 wake working seamlessly.
    switch(&scene, "v1");
    host.script_reply(1, "", "delivered", "rollback ok");
    host.send("after-rollback", "live rollback");
    assert!(host.called(1));
    assert_eq!(scene.state("a")["session"]["woken"]["ok"], true);
    assert!(host.pending("after-rollback").is_none());
}
