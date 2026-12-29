//! Multi status shows local record observations independently of synchronization.

use crate::common::Cluster;
use serde_json::json;
use std::{fs, path::PathBuf};

#[test]
fn status_counts_current_and_other_worktrees() {
    let cluster = Cluster::new("local-record", &["a"]);
    let machine = &cluster.machines[0];
    machine.install_origin();
    machine.config("aigit.follow", "false");
    let current = machine.connect("dirty");
    let other = machine.connect("unknown");
    let gitdir = machine
        .inner
        .git(&other, &["rev-parse", "--absolute-git-dir"]);
    fs::write(
        PathBuf::from(gitdir).join("aigit-apply.json"),
        "interrupted",
    )
    .unwrap();
    machine.config("aigit.recordAfter", "0");
    machine.run_queue();
    machine.write(&current, "unrecorded", "local only\n");

    let status = machine.inner.aigit_plain(
        &current,
        &["multi", "status", "--local-record", "--json"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(status.code, 0, "{} {}", status.out, status.err);
    assert_eq!(status.json["local_record"], json!({"gap": 1, "unknown": 1}));
    let plain = machine.multi(&["status", "--json"]);
    assert!(plain.json["trunk"].is_object(), "{}", plain.out);
    assert!(
        plain.json.get("local_record").is_none(),
        "没要就不核对：{}",
        plain.out
    );
    let text = aigit_multi::status::render(&status.json);
    assert!(
        text.contains("本机有 1 个目录有未记改动，1 个目录未能核对"),
        "{text}"
    );
}
