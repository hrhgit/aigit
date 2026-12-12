//! Automatic blocks, step two (`docs/plus/test.md`, “自动分块”):
//! - default-off `aigit-test.autoBlocks` switch
//! - auto-selection from `paths ∪ read_sets (seen + missing) ∪ aigit-graph`
//!   (including pathless named blocks)
//! - previously-missing file appearing triggers retest & cache invalidation
//! - `aigit-graph` `unknown` file (`parse_error`, `unsupported_language`, `binary`)
//!   and cold-start safely fall back to full run
//! - auto cache key invalidation on dependency change & reuse on revert
//! - periodic clean rebuild (by run count or age) cleaning the test checkout,
//!   setting `AIGIT_TEST_CLEAN=1`, and replacing stale `read_sets`

mod common;

use common::Lab;
use serde_json::Value;
use std::fs;
use std::path::Path;

fn ran_blocks(report: &Value) -> Vec<String> {
    report["units"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u["block"].as_str().map(str::to_string))
        .collect()
}

/// Seed a minimal valid Rust tree (`a/lib.rs`, `a/helper.rs`, `shared/util.rs`, `b/lib.rs`)
/// so `aigit-graph` recognizes every file as `ok` and tracks in-package refs.
fn seed_rust_tree(lab: &Lab) -> std::path::PathBuf {
    let w = lab.connect("w");
    lab.write(&w, "a/Cargo.toml", "[package]\nname = \"a\"\n");
    lab.write(&w, "a/helper.rs", "pub fn helper_a() -> i32 {\n    1\n}\n");
    lab.write(
        &w,
        "a/lib.rs",
        "pub fn api_a() -> i32 {\n    helper_a()\n}\n",
    );
    lab.write(&w, "shared/Cargo.toml", "[package]\nname = \"shared\"\n");
    lab.write(
        &w,
        "shared/util.rs",
        "pub fn shared_fn() -> i32 {\n    10\n}\n",
    );
    lab.write(&w, "b/Cargo.toml", "[package]\nname = \"b\"\n");
    lab.land_file(&w, "b/lib.rs", "pub fn api_b() -> i32 {\n    2\n}\n");
    w
}

/// Install a deterministic mock `aigit-readfs` whose recorded `read` / `missing`
/// arrays come from per-block JSON files `<dir>/<block>.json` (`{"read":[...],"missing":[...]}`).
fn install_mock_readfs(lab: &Lab, cfg_dir: &Path) {
    fs::create_dir_all(cfg_dir).unwrap();
    let bin = lab.root.join("bin").join("aigit-readfs");
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = check ]; then echo '{{\"ok\":true}}'; exit 0; fi\n\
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
         f='{dir}/'\"$AIGIT_TEST_BLOCK\"'.json'\n\
         reads='[]'\n\
         missing='[]'\n\
         if [ -f \"$f\" ]; then\n\
           reads=$(sed -n '1p' \"$f\")\n\
           missing=$(sed -n '2p' \"$f\")\n\
         fi\n\
         [ -z \"$reads\" ] && reads='[]'\n\
         [ -z \"$missing\" ] && missing='[]'\n\
         printf '{{\"ok\":true,\"exit_code\":%d,\"read\":%s,\"stat\":[],\"missing\":%s,\"written\":[],\"listed\":[]}}\\n' \"$code\" \"$reads\" \"$missing\" > \"$out\"\n\
         exit \"$code\"\n",
        dir = cfg_dir.display(),
    );
    fs::write(&bin, script).unwrap();
    std::process::Command::new("chmod")
        .args(["+x"])
        .arg(&bin)
        .status()
        .unwrap();
}

fn set_mock_reads(cfg_dir: &Path, block: &str, read_json: &str, missing_json: &str) {
    fs::write(
        cfg_dir.join(format!("{block}.json")),
        format!("{read_json}\n{missing_json}\n"),
    )
    .unwrap();
}

/// With default config (`autoBlocks = false`), Step 1 behavior is unchanged:
/// a read outside `paths` raises an `uncovered` alarm, does NOT select only that
/// block, and turning `autoBlocks = true` suppresses `uncovered`.
#[test]
fn auto_blocks_off_by_default_preserves_step_one_and_suppresses_uncovered_when_on() {
    let lab = Lab::new("auto-default-off");
    let mock_dir = lab.root.join("mock-reads");
    install_mock_readfs(&lab, &mock_dir);
    set_mock_reads(&mock_dir, "a", r#"["a/lib.rs","shared/util.rs"]"#, "[]");
    set_mock_reads(&mock_dir, "b", r#"["b/lib.rs"]"#, "[]");
    let w = seed_rust_tree(&lab);

    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/"]);
    lab.git(&repo, &["config", "aigit-test.block.b.cmd", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.b.paths", "b/"]);

    // Default (`autoBlocks = false`): Step 1 reports `uncovered` for `shared/util.rs`.
    assert_eq!(lab.test_run(false)["passed"], true);
    let alarms = lab.test_status()["alarms"].as_array().cloned().unwrap();
    assert!(
        alarms
            .iter()
            .any(|a| a["kind"] == "uncovered" && a["block"] == "a"),
        "Step 1 must still report uncovered alarm by default: {alarms:?}"
    );

    // Changing `shared/util.rs` while `autoBlocks = false` is unmatched -> runs BOTH a and b.
    lab.land_file(&w, "shared/util.rs", "pub fn shared_fn() -> i32 { 11 }\n");
    let r = lab.test_run(false);
    assert_eq!(ran_blocks(&r), vec!["a", "b"], "{r}");

    // Flip `autoBlocks = true`: `uncovered` disappears immediately, and changing
    // `shared/util.rs` now selects ONLY block `a`!
    lab.git(&repo, &["config", "aigit-test.autoBlocks", "true"]);
    assert!(
        lab.test_status()["alarms"].as_array().unwrap().is_empty(),
        "autoBlocks=true must suppress Step 1 uncovered alarms"
    );
    // A new dependency strategy is a new definition: each block is tested
    // once under it, even on the same main.
    let r1 = lab.test_run(false);
    assert_eq!(ran_blocks(&r1), vec!["a", "b"], "{r1}");
    lab.land_file(&w, "shared/util.rs", "pub fn shared_fn() -> i32 { 12 }\n");
    let r2 = lab.test_run(false);
    assert_eq!(ran_blocks(&r2), vec!["a"], "must auto-select only a: {r2}");
    assert_eq!(r2["units"][0]["cached"], false, "{r2}");
}

/// Real `aigit-readfs` FUSE + real `aigit-graph` end-to-end:
/// named blocks WITHOUT hand-written `paths` still record read sets, auto-select
/// via cross-package runtime read set AND via in-package `aigit-graph` deps.
#[test]
fn auto_select_by_read_set_and_graph_works_even_for_pathless_blocks() {
    let lab = Lab::new("auto-real-readfs-graph");
    if !lab.install_readfs() {
        return;
    }
    let w = seed_rust_tree(&lab);
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.autoBlocks", "true"]);
    // Neither block has hand-written `paths`!
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.block.a.cmd",
            "cat a/lib.rs shared/util.rs > /dev/null",
        ],
    );
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.block.b.cmd",
            "cat b/lib.rs > /dev/null",
        ],
    );

    // Run 1 (cold start): runs both blocks and records their read sets via real FUSE.
    let r1 = lab.test_run(false);
    assert_eq!(r1["passed"], true, "{r1}");
    assert_eq!(ran_blocks(&r1), vec!["a", "b"], "{r1}");

    // Run 2: edit `shared/util.rs` (in `a`'s read set only, different package) -> ONLY `a`!
    lab.land_file(&w, "shared/util.rs", "pub fn shared_fn() -> i32 { 20 }\n");
    let r2 = lab.test_run(false);
    assert_eq!(r2["passed"], true, "{r2}");
    assert_eq!(ran_blocks(&r2), vec!["a"], "read set selects only a: {r2}");
    assert_eq!(r2["units"][0]["cached"], false, "{r2}");

    // Run 3: edit `a/helper.rs` (never read by `cat`, reached via `aigit-graph` from `a/lib.rs`) -> ONLY `a`!
    lab.land_file(&w, "a/helper.rs", "pub fn helper_a() -> i32 { 2 }\n");
    let r3 = lab.test_run(false);
    assert_eq!(r3["passed"], true, "{r3}");
    assert_eq!(ran_blocks(&r3), vec!["a"], "graph selects only a: {r3}");
    assert_eq!(r3["units"][0]["cached"], false, "{r3}");

    // Run 4: edit `b/lib.rs` -> ONLY `b`!
    lab.land_file(&w, "b/lib.rs", "pub fn api_b() -> i32 { 3 }\n");
    let r4 = lab.test_run(false);
    assert_eq!(r4["passed"], true, "{r4}");
    assert_eq!(ran_blocks(&r4), vec!["b"], "only b should run: {r4}");
    assert_eq!(r4["units"][0]["cached"], false, "{r4}");
}

/// Real `aigit-readfs` FUSE: a file looked for while absent (`missing`) triggers
/// retest and invalidates the cache key once it appears, and deleting it again
/// hits the earlier `absent` cache entry cleanly.
#[test]
fn missing_file_appearing_triggers_retest_and_invalidates_cache_key() {
    let lab = Lab::new("auto-missing-file");
    if !lab.install_readfs() {
        return;
    }
    let w = seed_rust_tree(&lab);
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.autoBlocks", "true"]);
    let cmd_a = "cat a/lib.rs > /dev/null; \
                 if [ -f a/override.rs ]; then \
                   if grep -q bad a/override.rs; then echo override-bad >&2; exit 1; fi; \
                 fi";
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", cmd_a]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/lib.rs"]);
    lab.git(
        &repo,
        &[
            "config",
            "aigit-test.block.b.cmd",
            "cat b/lib.rs > /dev/null",
        ],
    );
    lab.git(&repo, &["config", "aigit-test.block.b.paths", "b/lib.rs"]);

    // Run 1 (cold start): probes absent `a/override.rs` -> stored in `read_sets.missing`.
    assert_eq!(lab.test_run(false)["passed"], true);

    // Run 2: warm an `"auto"` cache entry for block `a` with `a/override.rs = absent`.
    lab.land_file(&w, "a/lib.rs", "pub fn api_a() -> i32 { helper_a() + 1 }\n");
    let r2 = lab.test_run(false);
    assert_eq!(ran_blocks(&r2), vec!["a"], "{r2}");
    assert_eq!(r2["units"][0]["cached"], false, "{r2}");

    // Run 3: create `a/override.rs` (outside `paths = ["a/lib.rs"]`!) with failing content:
    // MUST select ONLY `a`, miss cache (absent -> present), and catch the failure!
    let bad = lab.land_file(&w, "a/override.rs", "// bad\npub fn ov() {}\n");
    let r3 = lab.test_run(false);
    assert_eq!(
        r3["passed"], false,
        "appearing missing file must fail: {r3}"
    );
    assert_eq!(
        ran_blocks(&r3),
        vec!["a"],
        "only a probed a/override.rs: {r3}"
    );
    assert_eq!(r3["units"][0]["cached"], false, "{r3}");
    assert_eq!(r3["units"][0]["culprit"], bad, "{r3}");

    // Run 4: delete `a/override.rs` again -> selects ONLY `a`, matches Run 2's `absent` cache key!
    fs::remove_file(w.join("a/override.rs")).unwrap();
    let landed = lab.aigit_ok(&w, &["land"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
    let r4 = lab.test_run(false);
    assert_eq!(r4["passed"], true, "{r4}");
    assert_eq!(ran_blocks(&r4), vec!["a"], "{r4}");
    assert_eq!(
        r4["units"][0]["cached"], true,
        "deleting missing file back to Run 2 tree must reuse `absent` cache: {r4}"
    );
}

/// Touching a file marked `unknown` by `aigit-graph` (`parse_error`,
/// `unsupported_language`, or `binary`) safely falls back to full run.
#[test]
fn unknown_file_change_falls_back_to_full_run() {
    let lab = Lab::new("auto-unknown-fallback");
    let mock_dir = lab.root.join("mock-reads");
    install_mock_readfs(&lab, &mock_dir);
    set_mock_reads(&mock_dir, "a", r#"["a/lib.rs"]"#, "[]");
    set_mock_reads(&mock_dir, "b", r#"["b/lib.rs"]"#, "[]");
    let w = seed_rust_tree(&lab);

    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.autoBlocks", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/"]);
    lab.git(&repo, &["config", "aigit-test.block.b.cmd", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.b.paths", "b/"]);

    // Run 1 (cold start).
    assert_eq!(lab.test_run(false)["passed"], true);

    // Sanity check: valid `.rs` change in `a/` runs ONLY `a`.
    lab.land_file(&w, "a/lib.rs", "pub fn api_a() -> i32 { 10 }\n");
    assert_eq!(ran_blocks(&lab.test_run(false)), vec!["a"]);

    // 1) `parse_error`: broken Rust syntax in `a/lib.rs` -> falls back to BOTH `a` and `b`.
    lab.land_file(&w, "a/lib.rs", "pub fn broken( {{{ <<< >>> )))");
    assert_eq!(
        ran_blocks(&lab.test_run(false)),
        vec!["a", "b"],
        "parse_error must fall back to full run"
    );
    // Recovering from `parse_error` (still unknown in `before`) also runs full safely.
    lab.land_file(&w, "a/lib.rs", "pub fn api_a() -> i32 { 11 }\n");
    assert_eq!(ran_blocks(&lab.test_run(false)), vec!["a", "b"]);

    // 2) `unsupported_language`: `.go` file inside `a/` -> falls back to BOTH `a` and `b`.
    lab.land_file(&w, "a/extra.go", "package a\nfunc main() {}\n");
    assert_eq!(
        ran_blocks(&lab.test_run(false)),
        vec!["a", "b"],
        "unsupported_language must fall back to full run"
    );

    // 3) `binary`: NUL/non-UTF-8 bytes in `a/lib.rs` -> falls back to BOTH `a` and `b`.
    fs::write(w.join("a/lib.rs"), b"pub fn bin() {}\0\xff\xfe").unwrap();
    assert_eq!(lab.aigit_ok(&w, &["land"])["entry"]["state"], "landed");
    assert_eq!(
        ran_blocks(&lab.test_run(false)),
        vec!["a", "b"],
        "binary file must fall back to full run"
    );
}

/// Without recorded read sets (cold start: e.g. `readSet = false` or newly added
/// block), `autoBlocks = true` safely falls back to running all blocks.
#[test]
fn cold_start_without_read_sets_safely_falls_back_to_full_run() {
    let lab = Lab::new("auto-cold-start");
    let w = seed_rust_tree(&lab);
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.autoBlocks", "true"]);
    // No `aigit-readfs` installed in `<root>/bin` -> read sets stay empty (cold start).
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/"]);
    lab.git(&repo, &["config", "aigit-test.block.b.cmd", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.b.paths", "b/"]);

    assert_eq!(ran_blocks(&lab.test_run(false)), vec!["a", "b"]);
    lab.land_file(&w, "a/lib.rs", "pub fn api_a() -> i32 { 99 }\n");
    assert_eq!(
        ran_blocks(&lab.test_run(false)),
        vec!["a", "b"],
        "without read sets, autoBlocks must stay in safe full-run fallback"
    );
}

/// Cache key includes automatic dependencies: changing a file ONLY in `a`'s read
/// set invalidates `a`'s cache (catching failures) even when `a/lib.rs` is unchanged,
/// and reverting that dependency back hits cache.
#[test]
fn auto_cache_key_invalidates_on_dep_change_and_reuses_on_revert() {
    let lab = Lab::new("auto-cache-key");
    let mock_dir = lab.root.join("mock-reads");
    install_mock_readfs(&lab, &mock_dir);
    set_mock_reads(&mock_dir, "a", r#"["a/lib.rs","shared/util.rs"]"#, "[]");
    set_mock_reads(&mock_dir, "b", r#"["b/lib.rs"]"#, "[]");
    let w = seed_rust_tree(&lab);

    let log = lab.root.join("runs.log");
    let cmd_a = format!(
        "echo run-a >> '{}'; if grep -q bad shared/util.rs; then echo bad-dep >&2; exit 1; fi",
        log.display()
    );
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.autoBlocks", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", &cmd_a]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/lib.rs"]);
    lab.git(&repo, &["config", "aigit-test.block.b.cmd", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.b.paths", "b/lib.rs"]);

    // Run 1 (cold start).
    assert_eq!(lab.test_run(false)["passed"], true);
    // Run 2: warm `"auto"` cache entry for `a` with `shared/util.rs` = v1.
    lab.land_file(&w, "a/lib.rs", "pub fn api_a() -> i32 { 2 }\n");
    let r2 = lab.test_run(false);
    assert_eq!(ran_blocks(&r2), vec!["a"], "{r2}");
    assert_eq!(r2["units"][0]["cached"], false, "{r2}");

    // Run 3: break ONLY `shared/util.rs` (`a/lib.rs` unchanged!) -> cache MISS and catches failure!
    let bad = lab.land_file(
        &w,
        "shared/util.rs",
        "// bad\npub fn shared_fn() -> i32 { 0 }\n",
    );
    let r3 = lab.test_run(false);
    assert_eq!(
        r3["passed"], false,
        "dep change must invalidate cache: {r3}"
    );
    assert_eq!(ran_blocks(&r3), vec!["a"], "{r3}");
    assert_eq!(r3["units"][0]["cached"], false, "{r3}");
    assert_eq!(r3["units"][0]["culprit"], bad, "{r3}");

    // Run 4: revert `shared/util.rs` back to initial content -> cache HIT, no re-exec!
    let count_before = fs::read_to_string(&log).unwrap().lines().count();
    lab.land_file(
        &w,
        "shared/util.rs",
        "pub fn shared_fn() -> i32 {\n    10\n}\n",
    );
    let r4 = lab.test_run(false);
    assert_eq!(r4["passed"], true, "{r4}");
    assert_eq!(ran_blocks(&r4), vec!["a"], "{r4}");
    assert_eq!(
        r4["units"][0]["cached"], true,
        "reverted dep must hit cache: {r4}"
    );
    assert_eq!(
        fs::read_to_string(&log).unwrap().lines().count(),
        count_before
    );
}

/// Periodic clean rebuild (both run-count cadence and age cadence):
/// cleans untracked build cache in the test directory, passes `AIGIT_TEST_CLEAN=1`,
/// runs all named blocks fresh, and replaces stale `read_sets`.
#[test]
fn periodic_clean_rebuild_cleans_dir_and_replaces_stale_read_set() {
    let lab = Lab::new("auto-clean-refresh");
    let mock_dir = lab.root.join("mock-reads");
    install_mock_readfs(&lab, &mock_dir);
    // Initially BOTH `a` and `b` read `shared/util.rs`.
    set_mock_reads(&mock_dir, "a", r#"["a/lib.rs","shared/util.rs"]"#, "[]");
    set_mock_reads(&mock_dir, "b", r#"["b/lib.rs","shared/util.rs"]"#, "[]");
    let w = seed_rust_tree(&lab);

    let trace = lab.root.join("clean.trace");
    let cmd_a = format!(
        "had=no; [ -f .build-cache/warm ] && had=yes; \
         echo \"a:clean=${{AIGIT_TEST_CLEAN:-0}}:had_cache=$had\" >> '{}'; \
         mkdir -p .build-cache; echo 1 > .build-cache/warm",
        trace.display()
    );
    let cmd_b = format!(
        "echo \"b:clean=${{AIGIT_TEST_CLEAN:-0}}\" >> '{}'",
        trace.display()
    );
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit-test.autoBlocks", "true"]);
    lab.git(&repo, &["config", "aigit-test.readSetRefreshRuns", "2"]);
    lab.git(&repo, &["config", "aigit-test.readSetRefreshDays", "0"]);
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", &cmd_a]);
    lab.git(&repo, &["config", "aigit-test.block.a.paths", "a/lib.rs"]);
    lab.git(&repo, &["config", "aigit-test.block.b.cmd", &cmd_b]);
    lab.git(&repo, &["config", "aigit-test.block.b.paths", "b/lib.rs"]);

    // Run 1 (cold start): builds `.build-cache/warm`, runs_since = 0.
    assert_eq!(lab.test_run(false)["passed"], true);
    // Refactor: block `a` no longer reads `shared/util.rs`.
    set_mock_reads(&mock_dir, "a", r#"["a/lib.rs"]"#, "[]");

    // Run 2 (incremental #1, runs_since 0 -> 1): keeps `.build-cache/warm`, `AIGIT_TEST_CLEAN` unset,
    // read set only grows so `shared/util.rs` is still in `a`'s read set for now.
    lab.land_file(&w, "a/lib.rs", "pub fn api_a() -> i32 { 2 }\n");
    let r2 = lab.test_run(false);
    assert_eq!(ran_blocks(&r2), vec!["a"], "{r2}");
    let t2 = fs::read_to_string(&trace).unwrap();
    assert!(
        t2.lines().last() == Some("a:clean=0:had_cache=yes"),
        "incremental run must preserve build cache and leave AIGIT_TEST_CLEAN unset:\n{t2}"
    );

    // Run 3 (incremental #2, runs_since + 1 == 2 >= 2): triggers periodic CLEAN REBUILD!
    lab.land_file(&w, "a/lib.rs", "pub fn api_a() -> i32 { 3 }\n");
    let r3 = lab.test_run(false);
    assert_eq!(r3["passed"], true, "{r3}");
    assert_eq!(
        ran_blocks(&r3),
        vec!["a", "b"],
        "clean rebuild runs all blocks: {r3}"
    );
    assert!(
        r3["units"]
            .as_array()
            .unwrap()
            .iter()
            .all(|u| u["cached"] == false),
        "clean rebuild bypasses cache: {r3}"
    );
    let t3 = fs::read_to_string(&trace).unwrap();
    let last_two: Vec<&str> = t3.lines().rev().take(2).collect();
    assert_eq!(
        last_two,
        vec!["b:clean=1", "a:clean=1:had_cache=no"],
        "clean rebuild must wipe .build-cache and set AIGIT_TEST_CLEAN=1:\n{t3}"
    );

    // Run 4: edit ONLY `shared/util.rs` -> stale dep was dropped from `a` by clean rebuild,
    // so ONLY `b` runs now!
    lab.land_file(&w, "shared/util.rs", "pub fn shared_fn() -> i32 { 30 }\n");
    let r4 = lab.test_run(false);
    assert_eq!(
        ran_blocks(&r4),
        vec!["b"],
        "stale read-set dep must be removed after clean rebuild: {r4}"
    );

    // Also verify day-based cadence (`readSetRefreshDays`): disable run-count trigger,
    // backdate `read_set_refreshed_at` by 8 days -> next commit triggers clean rebuild.
    lab.git(&repo, &["config", "aigit-test.readSetRefreshRuns", "0"]);
    lab.git(&repo, &["config", "aigit-test.readSetRefreshDays", "7"]);
    let conn = rusqlite::Connection::open(lab.test_state_dir().join("state.db")).unwrap();
    let old_ts = aigit_test::now() - 8 * 86400;
    conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('read_set_refreshed_at', ?1)",
        [old_ts.to_string()],
    )
    .unwrap();
    drop(conn);

    lab.land_file(&w, "b/lib.rs", "pub fn api_b() -> i32 { 5 }\n");
    let r5 = lab.test_run(false);
    assert_eq!(
        ran_blocks(&r5),
        vec!["a", "b"],
        "age cadence must trigger clean rebuild of all blocks: {r5}"
    );
    let t5 = fs::read_to_string(&trace).unwrap();
    let tail: Vec<&str> = t5.lines().rev().take(2).collect();
    assert_eq!(tail, vec!["b:clean=1", "a:clean=1:had_cache=no"], "{t5}");
}
