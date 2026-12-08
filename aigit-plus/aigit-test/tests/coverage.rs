//! Automatic blocks, step one (`docs/plus/test.md`, “自动分块”): only check.
//! A block's runtime read set (through `aigit-readfs`) and the files the
//! dependency graph reaches from its own files, on main before and after,
//! are compared with `aigit-test.block.<name>.paths`; what is not covered
//! is an `uncovered` alarm in `aigit test status`.

mod common;

use common::Lab;
use serde_json::Value;
use std::fs;

fn uncovered(lab: &Lab, block: &str) -> Vec<(String, String)> {
    let st = lab.test_status();
    let alarms = st["alarms"].as_array().cloned().unwrap_or_default();
    alarms
        .iter()
        .filter(|a| a["kind"] == "uncovered" && a["block"] == block)
        .flat_map(|a| a["files"].as_array().cloned().unwrap_or_default())
        .map(|f| (str_of(&f["path"]), str_of(&f["source"])))
        .collect()
}

fn str_of(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn pair(path: &str, source: &str) -> (String, String) {
    (path.to_string(), source.to_string())
}

/// A block reads a file outside its paths: an alarm, until the paths cover
/// it. The read set only grows: a later run that no longer reads the file
/// does not take it out.
#[test]
fn a_read_outside_the_block_is_an_alarm_and_reads_only_grow() {
    let lab = Lab::new("cover-read");
    if !lab.install_readfs() {
        return;
    }
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.readSet", "true"]);
    lab.git(&repo, &["config", "aigit-test.graphCheck", "false"]);
    let reads_other = "cat a/file.txt other.txt global.cfg > /dev/null";
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", reads_other]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/"]);
    lab.git(&repo, &["config", "aigit-test.global", "global.cfg"]);
    assert_eq!(lab.test_run(false)["passed"], true);

    // `other.txt` was read and is not in `a/`; `global.cfg` is a global.
    assert_eq!(uncovered(&lab, "a"), [pair("other.txt", "read")]);
    let text = lab.test_cmd(&["status"]).out;
    assert!(text.contains("块 a 读了或依赖图上引用到 1 个"), "{text}");
    // `aigit status` sums up the alarms of installed plugins.
    assert_eq!(lab.test_cmd(&["install"]).code, 0);
    let st = lab.aigit_ok(&repo, &["status"]);
    assert!(st["plugins"].to_string().contains("other.txt"), "{st}");
    assert_eq!(lab.test_cmd(&["uninstall"]).code, 0);

    // Added to the paths: the alarm goes at once, nothing has to run.
    lab.git(
        &repo,
        &["config", "--add", "aigit-test.block.a.paths", "other.txt"],
    );
    assert!(uncovered(&lab, "a").is_empty());

    // It no longer reads `other.txt`; the read set still has it.
    lab.git(
        &repo,
        &["config", "aigit-test.block.a.cmd", "cat a/file.txt"],
    );
    lab.git(
        &repo,
        &["config", "--unset", "aigit-test.block.a.paths", "other.txt"],
    );
    let w = lab.connect("w");
    lab.land_file(&w, "a/file.txt", "ok again\n");
    let r = lab.test_run(false);
    assert_eq!(r["units"][0]["cached"], false, "{r}");
    assert_eq!(uncovered(&lab, "a"), [pair("other.txt", "read")]);
}

/// The graph of main before and after are both looked at: the reference to
/// `a/util.rs` is dropped by this landing, so only the graph before reaches
/// it; once main has moved past it, it is not reached any more.
#[test]
fn the_graph_before_and_after_are_both_looked_at() {
    let lab = Lab::new("cover-graph");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.readSet", "false"]);
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/lib.rs"]);
    let w = lab.connect("w");
    lab.write(&w, "a/util.rs", "pub fn helper_of_a() -> i32 {\n    1\n}\n");
    lab.land_file(
        &w,
        "a/lib.rs",
        "pub fn api() -> i32 {\n    helper_of_a()\n}\n",
    );
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(uncovered(&lab, "a"), [pair("a/util.rs", "graph")]);

    lab.land_file(&w, "a/lib.rs", "pub fn api() -> i32 {\n    2\n}\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(
        uncovered(&lab, "a"),
        [pair("a/util.rs", "graph")],
        "main before still reaches it"
    );

    lab.land_file(&w, "a/lib.rs", "pub fn api() -> i32 {\n    3\n}\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(uncovered(&lab, "a").is_empty());

    // Turned off: nothing is checked against the graph.
    lab.git(&repo, &["config", "aigit-test.graphCheck", "false"]);
    lab.land_file(
        &w,
        "a/lib.rs",
        "pub fn api() -> i32 {\n    helper_of_a()\n}\n",
    );
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(uncovered(&lab, "a").is_empty());
}

/// `aigit-readfs` is there but cannot mount after all: the command runs as
/// it is, its result stands, and nothing is read into the read set.
#[test]
fn a_readfs_that_cannot_mount_falls_back_to_running_as_is() {
    let lab = Lab::new("cover-nomount");
    let bin = lab.root.join("bin").join("aigit-readfs");
    let script = "#!/bin/sh\n\
        if [ \"$1\" = check ]; then echo '{\"ok\":true}'; exit 0; fi\n\
        while [ \"$1\" != --out ]; do shift; done\n\
        echo '{\"ok\":false,\"error\":\"mount\",\"message\":\"no\",\"data\":null}' > \"$2\"\n\
        exit 125\n";
    fs::write(&bin, script).unwrap();
    std::process::Command::new("chmod")
        .arg("+x")
        .arg(&bin)
        .status()
        .unwrap();
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.graphCheck", "false"]);
    let cmd = format!(
        "cat other.txt > /dev/null; echo ran >> '{}'",
        lab.root.join("runs").display()
    );
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", &cmd]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/"]);
    let r = lab.test_run(false);
    assert_eq!(r["passed"], true, "{r}");
    let runs = fs::read_to_string(lab.root.join("runs")).unwrap();
    assert_eq!(runs.lines().count(), 1, "{runs}");
    assert!(uncovered(&lab, "a").is_empty());
}

/// Without `aigit-readfs` (not installed, another system), blocks run as
/// they are and only the graph is checked.
#[test]
fn without_readfs_only_the_graph_is_checked() {
    let lab = Lab::new("cover-noreadfs");
    let repo = lab.repo();
    lab.git(
        &repo,
        &["config", "aigit-test.block.a.cmd", "cat other.txt"],
    );
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/"]);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(uncovered(&lab, "a").is_empty());
}

/// Install a mock `aigit-readfs` that records each invocation in `log` and
/// writes the read list from `reads_file` (comma-separated) into `--out`.
fn install_mock_readfs(lab: &Lab, log: &std::path::Path, reads_file: &std::path::Path) {
    let bin = lab.root.join("bin").join("aigit-readfs");
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = check ]; then echo '{{\"ok\":true}}'; exit 0; fi\n\
         echo \"$AIGIT_TEST_BLOCK\" >> '{log}'\n\
         out=''\n\
         while [ $# -gt 0 ]; do\n\
           case \"$1\" in\n\
             --out) out=\"$2\"; shift 2 ;;\n\
             --) shift; break ;;\n\
             *) shift ;;\n\
           esac\n\
         done\n\
         \"$@\"\n\
         code=$?\n\
         reads=$(cat '{rf}' 2>/dev/null || echo '[]')\n\
         printf '{{\"ok\":true,\"exit_code\":%d,\"read\":%s,\"stat\":[],\"missing\":[],\"written\":[],\"listed\":[]}}\\n' \"$code\" \"$reads\" > \"$out\"\n\
         exit \"$code\"\n",
        log = log.display(),
        rf = reads_file.display(),
    );
    fs::write(&bin, script).unwrap();
    std::process::Command::new("chmod")
        .arg("+x")
        .arg(&bin)
        .status()
        .unwrap();
}

/// `@all` (`aigit-test.cmd`) and named blocks without `paths` cover the whole
/// tree and are never checked by `coverage`, so they must NOT pay FUSE overhead.
#[test]
fn all_and_pathless_blocks_do_not_invoke_readfs() {
    let lab = Lab::new("cover-skip-readfs");
    let log = lab.root.join("readfs.log");
    let rf = lab.root.join("reads.json");
    fs::write(&rf, r#"["a/file.txt"]"#).unwrap();
    install_mock_readfs(&lab, &log, &rf);

    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.graphCheck", "false"]);
    lab.git(&repo, &["config", "aigit-test.cmd", "true"]);
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(
        !log.exists(),
        "@all must not invoke aigit-readfs: {:?}",
        fs::read_to_string(&log)
    );

    // Replace `@all` with one pathless block (`open`) and one block with `paths` (`scoped`).
    lab.git(&repo, &["config", "--unset", "aigit-test.cmd"]);
    lab.git(&repo, &["config", "aigit-test.block.open.cmd", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.scoped.cmd", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.scoped.paths", "a/"]);
    assert_eq!(
        lab.test_run_args(&["run", "--fresh", "--json"])["passed"],
        true
    );

    let calls = fs::read_to_string(&log).unwrap_or_default();
    let names: Vec<&str> = calls.lines().collect();
    assert_eq!(
        names,
        vec!["scoped"],
        "only blocks with paths may invoke aigit-readfs: {calls}"
    );
}

/// `run --fresh` on a passing block replaces its stored `read_sets` so
/// dependencies removed during refactoring stop firing stale `uncovered` alarms.
#[test]
fn fresh_passing_run_rebuilds_read_set_and_clears_stale_uncovered() {
    let lab = Lab::new("cover-fresh-reset");
    let log = lab.root.join("readfs.log");
    let rf = lab.root.join("reads.json");
    install_mock_readfs(&lab, &log, &rf);

    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.graphCheck", "false"]);
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/"]);

    // First run reads `other.txt` outside `a/` -> `uncovered` alarm.
    fs::write(&rf, r#"["a/file.txt","other.txt"]"#).unwrap();
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(uncovered(&lab, "a"), [pair("other.txt", "read")]);

    // Normal incremental run no longer reads `other.txt` -> read set only grows.
    fs::write(&rf, r#"["a/file.txt"]"#).unwrap();
    let w = lab.connect("w");
    lab.land_file(&w, "a/file.txt", "v2\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    assert_eq!(uncovered(&lab, "a"), [pair("other.txt", "read")]);

    // `--fresh` passing run rebuilds the read set -> stale `other.txt` alarm clears!
    assert_eq!(
        lab.test_run_args(&["run", "--fresh", "--json"])["passed"],
        true
    );
    assert!(uncovered(&lab, "a").is_empty());
}
