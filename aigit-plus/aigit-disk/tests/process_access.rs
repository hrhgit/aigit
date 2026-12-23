//! 用临时仓库和模拟的平台助手核对权限请求，测试不会触发系统授权。
#![cfg(all(debug_assertions, any(target_os = "macos", target_os = "linux")))]

mod common;

use common::{Lab, make_tagged_cache, process_snapshot, set_worktree_age};
use std::fs;

#[test]
fn incomplete_snapshot_keeps_idle_cache_and_expired_worktree_without_prompting() {
    let lab = Lab::new("partial-snapshot");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 700_000, 4096);
    set_worktree_age(&wt, 700_000);
    process_snapshot(&lab, &[], 2);
    lab.write_exec(
        lab.bin_dir.join("aigit-platform"),
        "#!/bin/sh\ntouch \"$HOME/requested\"\nexit 1\n",
    );

    let du = lab.disk(&["du", "--json"]);
    assert_eq!(du.json["skipped_procs"], 2, "{}", du.out);
    assert_eq!(du.json["totals"]["cleanable"], 0);
    let clean = lab.disk(&["clean", "--json"]);
    assert_eq!(clean.code, 0, "{}", clean.out);
    assert_eq!(clean.json["kept"][0]["reason"], "no_procs");
    assert_eq!(lab.sweep().code, 0);
    lab.config_set("aigit-disk.pruneExpire", "now");
    for args in [
        &["prune", "--expire", "7d", "--json"][..],
        &["prune", "--json"],
    ] {
        let out = lab.disk(args);
        assert_eq!(out.code, 0, "{}", out.out);
        let dirs = out.json["dirs"].as_array().unwrap();
        assert!(
            dirs.iter()
                .any(|d| d["reason"] == "no_procs" && d["verdict"] == "keep"),
            "{}",
            out.out
        );
    }
    assert!(cache.join("debug/artifact.bin").is_file());
    assert!(!lab.root.join("requested").exists());
}

#[test]
fn denied_or_incomplete_helper_never_allows_immediate_cleanup() {
    let lab = Lab::new("denied-snapshot");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    process_snapshot(&lab, &[], 1);
    lab.write_exec(
        lab.bin_dir.join("aigit-platform"),
        r#"#!/bin/sh
set -eu
while [ "$#" -gt 0 ]; do
  case "$1" in
    --caller-pid) shift; pid=$1 ;;
    --request-permission) request=yes ;;
  esac
  shift
done
test "$request" = yes
test "$pid" -gt 0
echo "$pid" >> "$HOME/requests"
echo '{"ok":false,"error":"permission_denied","message":"denied"}'
exit 1
"#,
    );
    for args in [
        &["clean", "--now", "--json"][..],
        &["prune", "--expire", "now", "--json"],
    ] {
        let out = lab.disk(args);
        assert_ne!(out.code, 0);
        assert_eq!(
            out.json["error"], "permission_denied",
            "{} {}",
            out.out, out.err
        );
        assert!(cache.join("debug/artifact.bin").is_file());
    }
    assert_eq!(
        fs::read_to_string(lab.root.join("requests"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    lab.write_exec(
        lab.bin_dir.join("aigit-platform"),
        r#"#!/bin/sh
echo '{"ok":true,"process_table":{"procs":[],"skipped":0}}'
"#,
    );
    let out = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(out.json["error"], "unavailable", "{}", out.out);
    assert!(cache.exists());
}

#[test]
fn scoped_preview_and_cleanup_use_complete_helper_result_for_selected_cache() {
    let lab = Lab::new("allowed-snapshot");
    let wt = lab.connect("worker");
    let outside = make_tagged_cache(&lab.repo(), "target", 40_000, 4096);
    let inside = make_tagged_cache(&wt, "target", 20_000, 4096);
    process_snapshot(&lab, &[], 1);
    lab.write_exec(
        lab.bin_dir.join("aigit-platform"),
        r#"#!/bin/sh
set -eu
while [ "$1" != --caller-pid ]; do shift; done
printf '{"ok":true,"process_table":{"skipped":0,"procs":[{"pid":%s,"ppid":0,"start_time":0,"cwd":null,"exe":null,"open_files":[]}]}}\n' "$2"
"#,
    );
    for dry in [true, false] {
        let mut args = vec!["clean", "--now", "--json", wt.to_str().unwrap()];
        if dry {
            args.push("-n");
        }
        let out = lab.disk(&args);
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
        assert_eq!(
            out.json["cleaned"].as_array().unwrap().len(),
            1,
            "{}",
            out.out
        );
        assert_eq!(inside.exists(), dry);
        assert!(outside.exists());
    }
}
