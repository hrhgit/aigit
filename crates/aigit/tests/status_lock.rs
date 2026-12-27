//! Worktree lock boundaries of read-only `aigit status`.

#[cfg(unix)]
use crate::common::{self, Lab, ReleaseGate, WAIT_LIMIT};
#[cfg(unix)]
use std::fs;

/// Two reverted landings require a real `git rev-list` in both Git modes.
/// Stop just that process and let a writer replace the version and move HEAD.
#[cfg(unix)]
#[test]
fn status_releases_the_directory_before_ordering_reverts() {
    let lab = Lab::new("status-revert-lock");
    let w = lab.connect("author");
    let start = lab.main();
    for file in ["first", "second"] {
        lab.write(&w, file, "landed\n");
        lab.quiet(&w, &["land"]);
    }
    lab.quiet(&w, &["revert", "--to", &start]);
    lab.quiet(&w, &["sync"]);
    lab.write(&w, "local", "published\n");
    lab.quiet(&w, &["publish"]);
    lab.write(&w, "local", "committed later\n");
    lab.git(&w, &["add", "local"]);
    lab.git(&w, &["commit", "-qm", "unpublished"]);
    let args = ["status", "--no-plugins", "--all-reverted"];
    let before = lab.quiet(&w, &args);
    assert_eq!(before["reverted_total"], 2, "{before}");
    assert_eq!(before["unpublished"]["commits"], 1, "{before}");
    assert!(before["status"]["version"]["commit"].is_string());

    let gitdir = lab.git(&w, &["rev-parse", "--absolute-git-dir"]);
    let gate = lab.root.join("history");
    let path = common::test_path([gate.clone()]);
    common::write_exec(
        &gate.join("git"),
        r#"#!/bin/sh
case " $* " in
    *" rev-list --topo-order --stdin "*)
        : > "$GATE/reached"
        while [ ! -f "$GATE/go" ]; do sleep 0.02; done
        ;;
esac
PATH="${PATH#*:}" exec git "$@"
"#,
    );
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            lab.run_timeout(
                &w,
                &args,
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("PATH", path.to_str().unwrap()),
                    ("GATE", gate.to_str().unwrap()),
                ],
                None,
                WAIT_LIMIT,
            )
        });
        let release = ReleaseGate(&gate);
        lab.wait_until("status ordering reverted landings", || {
            gate.join("reached").exists() || reader.is_finished()
        });
        assert!(gate.join("reached").exists());
        let lock = fs::File::options()
            .write(true)
            .open(std::path::Path::new(&gitdir).join("aigit-work.lock"))
            .unwrap();
        lock.try_lock()
            .expect("status still owns the directory during rev-list");
        drop(lock);

        let landed = lab.quiet(&w, &["land"]);
        assert!(common::landed(&landed), "{landed}");
        let after = lab.quiet(&w, &args);
        assert_ne!(after["head"], before["head"]);
        assert_ne!(after["main"], before["main"]);
        assert_eq!(after["unpublished"]["commits"], 0, "{after}");
        assert!(!reader.is_finished());
        drop(release);
        let read = reader.join().unwrap();
        assert_eq!(read.code, 0, "{} {}", read.out, read.err);
        assert_eq!(read.json, before);
    });
}
