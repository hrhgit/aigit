//! `aigit test run --fresh` (no outcome taken from the cache) and the note
//! on main kept up to date when the result on the same commit changes: the
//! last paragraph is always the newest result.

use crate::common;
use crate::common::Lab;
use std::fs;

/// A command whose verdict comes from a file outside the repository, so the
/// tree stays the same while the result changes (like a tester that was
/// broken and got fixed).
fn verdict_cmd(lab: &Lab) -> String {
    let verdict = lab.root.join("verdict");
    fs::write(&verdict, "fail\n").unwrap();
    format!(
        "echo ran >> '{}'; if grep -q fail '{}'; then echo 'stale failure' >&2; exit 1; fi",
        lab.root.join("runs").display(),
        verdict.display()
    )
}

fn runs(lab: &Lab) -> usize {
    fs::read_to_string(lab.root.join("runs"))
        .unwrap_or_default()
        .lines()
        .count()
}

fn note(lab: &Lab, commit: &str) -> String {
    lab.git(&lab.repo(), &["notes", "--ref", "aigit", "show", commit])
}

#[test]
fn fresh_reruns_without_the_cache_and_the_note_follows_the_result() {
    let lab = Lab::new("fresh");
    let cmd = verdict_cmd(&lab);
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.cmd", &cmd]);
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/"]);
    let main = lab.main();

    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!(runs(&lab), 1);
    assert_eq!(note(&lab, &main), "tests: fail\n- a：失败");

    // The tester is fixed. The same main again: nothing runs, the known
    // failure stands and the note gets nothing new.
    fs::write(lab.root.join("verdict"), "pass\n").unwrap();
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    assert_eq!(runs(&lab), 1);
    assert_eq!(
        note(&lab, &main),
        "tests: fail\n- a：失败",
        "same result: no new paragraph"
    );

    // `--fresh` runs every block again, not from the cache; the result
    // changed, so the note gets a new last paragraph and `aigit status`
    // says the newest.
    let r = lab.test_run_args(&["run", "--fresh", "--json"]);
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!(r["units"][0]["block"], "a", "{r}");
    assert_eq!(r["units"][0]["cached"], false, "{r}");
    assert_eq!(runs(&lab), 2);
    let text = note(&lab, &main);
    assert!(text.ends_with("\n\ntests: pass (a)"), "{text}");
    let st = lab.aigit_ok(&lab.repo(), &["status"]);
    let said = st["main_note"]["text"].as_str().unwrap_or("");
    assert!(said.trim_end().ends_with("tests: pass (a)"), "{st}");
    assert!(lab.test_status()["failures"].as_array().unwrap().is_empty());

    // Fresh again with the same result: it runs, nothing is appended.
    let r = lab.test_run_args(&["run", "--fresh", "--json"]);
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!(runs(&lab), 3);
    assert_eq!(note(&lab, &main), text, "still passing: nothing appended");

    // Another plugin appends a note from a different source: `tests` latest
    // paragraph is still `tests: pass`, so re-running does not append a duplicate.
    lab.git(
        &lab.repo(),
        &["notes", "--ref", "aigit", "append", "-m", "lint: ok", &main],
    );
    let with_lint = note(&lab, &main);
    let r = lab.test_run_args(&["run", "--fresh", "--json"]);
    assert_eq!(r["passed"], true, "{r}");
    assert_eq!(
        note(&lab, &main),
        with_lint,
        "other plugin note must not trigger duplicate tests: pass"
    );

    // External verdict flip makes the failure flaky: note has no `culprit:` line.
    let w = lab.connect("flaky-note");
    fs::write(lab.root.join("verdict"), "fail\n").unwrap();
    let flaky_main = lab.land_file(&w, "a/touch.txt", "x\n");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");
    let flaky_note = note(&lab, &flaky_main);
    assert!(
        flaky_note.starts_with("tests: flaky"),
        "flaky note first line must match flaky conclusion, not tests: fail: {flaky_note}"
    );
    assert!(
        !flaky_note.contains("culprit:"),
        "flaky note must not carry culprit: {flaky_note}"
    );
    let parsed = aigit_plugin_kit::notes::parse_tests_note(&flaky_note).unwrap();
    assert_eq!(parsed.outcome, aigit_plugin_kit::notes::TestsOutcome::Flaky);
    assert!(parsed.culprits.is_empty(), "{parsed:?}");

    // `aigit status` summary line on CURRENT main (`behind == 0`) agrees with flaky.
    let status_text_now = status_text(&lab, &lab.repo());
    assert!(
        status_text_now.contains("时好时坏") && !status_text_now.contains("tests: fail"),
        "aigit status summary on current main should match flaky conclusion:\n{status_text_now}"
    );

    // Once main advances past the flaky commit (`behind > 0`), JSON keeps the
    // structured `outcome: "flaky"`, while `aigit status` text stays quiet.
    let _later = advance_untested_commits(&lab, 3);
    let st_later = lab.aigit_ok(&lab.repo(), &["status", "--no-plugins"]);
    let flaky_entry = st_later["main_note"]["latest"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["source"] == "tests")
        .unwrap_or_else(|| panic!("missing tests source in main_note.latest: {st_later}"));
    assert_eq!(flaky_entry["commit"], flaky_main.as_str(), "{st_later}");
    assert_eq!(flaky_entry["behind"], 3, "{st_later}");
    assert_eq!(flaky_entry["outcome"], "flaky", "{st_later}");
    let status_text_later = status_text(&lab, &lab.repo());
    assert!(
        !status_text_later.contains("flaky")
            && !status_text_later.contains("时好时坏")
            && !status_text_later.contains("较早的主干提交")
            && !status_text_later.contains(&flaky_main[..8]),
        "older flaky note must not linger in aigit status text:\n{status_text_later}"
    );
}

#[test]
fn failing_note_writes_structured_culprit_commit() {
    let lab = Lab::new("structured-culprit");
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.a.cmd", "test ! -f a/broken.txt"],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/"]);

    assert_eq!(lab.test_run(false)["passed"], true);
    let w = lab.connect("break-note");
    let culprit = lab.land_file(&w, "a/broken.txt", "boom\n");
    let r = lab.test_run(false);
    assert_eq!(r["passed"], false, "{r}");

    let fail_note = note(&lab, &culprit);
    assert!(
        fail_note.contains(&format!("culprit: {culprit}")),
        "failing note must carry structured full culprit line: {fail_note}"
    );
    let parsed = aigit_plugin_kit::notes::parse_tests_note(&fail_note).unwrap();
    assert_eq!(parsed.outcome, aigit_plugin_kit::notes::TestsOutcome::Fail);
    assert_eq!(parsed.culprits, vec![culprit]);
}

/// A failing outcome cached before the change of how tests run is not
/// reused: the cache key names how results are made.
#[test]
fn cache_key_names_the_way_results_are_made() {
    let v = aigit_test::bisect::CACHE_VERSION;
    assert!(v.starts_with("v6/"), "{v}");
    assert!(v.ends_with(env!("CARGO_PKG_VERSION")), "{v}");
}

/// Helper: run human-readable `aigit status --no-plugins` in `dir`.
fn status_text(lab: &Lab, dir: &std::path::Path) -> String {
    let out = lab.aigit_raw(dir, &["status", "--no-plugins"], &[], None);
    assert_eq!(out.code, 0, "aigit status failed: {} {}", out.out, out.err);
    out.out
}

/// `aigit status` 文字里说明的标题行（顶格、带结论的那行）。说明正文缩进在下面，会合理地
/// 提到别的提交（失败“源自”哪个提交）；“主干已自动并进这个目录”一类提示也会带提交号。
/// 判断“不再提某个提交上的说明”只看标题行。
fn note_headers(txt: &str) -> Vec<&str> {
    txt.lines()
        .filter(|l| !l.starts_with(' ') && (l.contains("说明") || l.contains("tests: ")))
        .collect()
}

/// Helper: advance `refs/aigit/main` by `count` untested commits without modifying the tree.
fn advance_untested_commits(lab: &Lab, count: usize) -> String {
    let repo = lab.repo();
    let mut tip = lab.main();
    let tree = lab.git(&repo, &["rev-parse", &format!("{tip}^{{tree}}")]);
    for i in 1..=count {
        let msg = format!("untested-{i}");
        tip = lab.git(&repo, &["commit-tree", &tree, "-p", &tip, "-m", &msg]);
    }
    lab.git(&repo, &["update-ref", common::MAIN, &tip]);
    tip
}

/// 失败后又有一次通过（包含之后主干继续前进未测、以及别的插件挂说明）：
/// `--json` 的 `main_note.latest` 保留最新测过的通过提交及未测数，
/// 给人看的 `aigit status` 文字不再常驻较早提交上的 pass/ok，也绝不重提更早的失败。
#[test]
fn pass_after_fail_hides_earlier_failure_even_with_untested_commits_ahead() {
    let lab = Lab::new("pass-after-fail");
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.a.cmd", "test ! -f a/bad.txt"],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/"]);

    // 1. 基线通过 -> 引入失败落地 c_fail -> 测出失败并挂 tests: fail。
    assert_eq!(lab.test_run(false)["passed"], true);
    let w = lab.connect("fix-flow");
    let c_fail = lab.land_file(&w, "a/bad.txt", "broken\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert!(note(&lab, &c_fail).starts_with("tests: fail"));

    // 2. 修复落地 c_pass -> 测通过并挂 tests: pass。
    fs::remove_file(w.join("a/bad.txt")).unwrap();
    let r_land = lab.aigit_ok(&w, &["land"]);
    assert_eq!(r_land["entry"]["state"], "landed", "{r_land}");
    lab.settle();
    let c_pass = lab.main();
    assert_eq!(lab.test_run(false)["passed"], true);
    assert!(note(&lab, &c_pass).starts_with("tests: pass"));

    let txt_cur = status_text(&lab, &w);
    assert!(
        txt_cur.contains("tests: pass")
            && !txt_cur.contains("tests: fail")
            && !txt_cur.contains(&c_fail[..8]),
        "current main pass must hide earlier fail:\n{txt_cur}"
    );

    // 3. 主干往前走 3 个未测提交，且期间别的插件给中间提交挂了 lint: ok：
    //    `--json` 仍按来源保留 c_pass（behind=3, outcome=pass）与 c_mid，
    //    但给人看的 `aigit status` 文字不再常驻较早提交上的 pass/ok，也绝不提 c_fail。
    let c_mid = advance_untested_commits(&lab, 2);
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "append", "-m", "lint: ok", &c_mid],
    );
    let _c_head = advance_untested_commits(&lab, 1);

    let st = lab.aigit_ok(&w, &["status", "--no-plugins"]);
    let tests_latest = st["main_note"]["latest"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["source"] == "tests")
        .unwrap_or_else(|| panic!("missing tests source in main_note.latest: {st}"));
    assert_eq!(tests_latest["commit"], c_pass.as_str(), "{st}");
    assert_eq!(tests_latest["behind"], 3, "{st}");
    assert_eq!(tests_latest["outcome"], "pass", "{st}");
    assert!(
        tests_latest["text"]
            .as_str()
            .unwrap_or("")
            .starts_with("tests: pass"),
        "{st}"
    );

    let txt_lag = status_text(&lab, &w);
    assert!(
        note_headers(&txt_lag)
            .iter()
            .all(|l| !l.contains(&c_pass[..8]))
            && !txt_lag.contains("tests: pass")
            && !txt_lag.contains("lint: ok")
            && !txt_lag.contains("较早的主干提交"),
        "older pass/ok notes must not linger in status text:\n{txt_lag}"
    );
    assert!(
        !txt_lag.contains(&c_fail[..8]) && !txt_lag.contains("tests: fail"),
        "older failure must never reappear after newer pass:\n{txt_lag}"
    );
}

/// 失败后主干往前走 20 个提交但还没测：
/// `aigit status` 只显示最新测过的那个失败提交，并明确标明“之后还有 20 个提交没测”。
#[test]
fn fail_followed_by_untested_main_commits_states_lag_count() {
    let lab = Lab::new("fail-then-untested");
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.cmd", "test ! -f broken.txt"],
    );
    assert_eq!(lab.test_run(false)["passed"], true);

    let w = lab.connect("breaker");
    let c_fail = lab.land_file(&w, "broken.txt", "boom\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert!(note(&lab, &c_fail).starts_with("tests: fail"));

    let _tip = advance_untested_commits(&lab, 20);
    let st = lab.aigit_ok(&w, &["status", "--no-plugins"]);
    assert_eq!(st["main_note"]["commit"], c_fail.as_str(), "{st}");
    assert_eq!(st["main_note"]["behind"], 20, "{st}");
    assert_eq!(
        st["main_note"]["latest"].as_array().unwrap().len(),
        1,
        "{st}"
    );

    let txt = status_text(&lab, &w);
    assert!(
        txt.contains(&format!(
            "最新测过的是较早的主干提交 {}（非当前主干，之后还有 20 个提交没测）：tests: fail",
            &c_fail[..8]
        )),
        "expected untested count on older failing commit:\n{txt}"
    );
}

/// 连续几次失败后主干继续往前走未测：
/// `aigit status` 只显示最新测过的那一次失败提交及之后的未测数，不显示更早的失败提交。
#[test]
fn consecutive_failures_show_only_latest_tested_commit() {
    let lab = Lab::new("consecutive-fails");
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.cmd", "test ! -f broken.txt"],
    );
    assert_eq!(lab.test_run(false)["passed"], true);

    let w = lab.connect("series");
    let c1 = lab.land_file(&w, "broken.txt", "fail-1\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let c2 = lab.land_file(&w, "other.txt", "still-broken-2\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let c3 = lab.land_file(&w, "other.txt", "still-broken-3\n");
    assert_eq!(lab.test_run(false)["passed"], false);

    for c in [&c1, &c2, &c3] {
        assert!(
            note(&lab, c).starts_with("tests: fail"),
            "missing note on {c}"
        );
    }

    let _tip = advance_untested_commits(&lab, 2);
    let st = lab.aigit_ok(&w, &["status", "--no-plugins"]);
    assert_eq!(st["main_note"]["commit"], c3.as_str(), "{st}");
    assert_eq!(st["main_note"]["behind"], 2, "{st}");

    let txt = status_text(&lab, &w);
    assert!(
        txt.contains(&format!(
            "最新测过的是较早的主干提交 {}（非当前主干，之后还有 2 个提交没测）：tests: fail",
            &c3[..8]
        )),
        "must report latest failing commit c3:\n{txt}"
    );
    // c3 的说明正文写着失败源自 c1，那是该说的；不该有的是 c1/c2 自己那几条说明。
    let headers = note_headers(&txt);
    assert!(
        headers.len() == 1 && !headers[0].contains(&c1[..8]) && !headers[0].contains(&c2[..8]),
        "must not mention notes on earlier failing commits c1/c2:\n{txt}"
    );
}

/// 进程在 `commit_round` 记完 `last_tested` 后、尚未把 note 写入 `refs/notes/aigit` 前中断：
/// 后台 worker 醒来时即使没有新提交，也必须把持久化在 `state.db` 里的 `pending_note`
/// 补写到主干，避免 `aigit status` 永远停留在更早提交上的 `tests: fail`。
#[test]
fn interrupted_note_flush_recovers_on_worker_restart_and_hides_old_fail() {
    let lab = Lab::new("pending-note-recover");
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.cmd", "test ! -f broken.txt"],
    );
    assert_eq!(lab.test_run(false)["passed"], true);

    let w = lab.connect("recover");
    let c_fail = lab.land_file(&w, "broken.txt", "boom\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert!(note(&lab, &c_fail).starts_with("tests: fail"));

    // 模拟 c_pass 已经通过并写入 state.db（last_tested = c_pass + pending_note），
    // 但进程在写 git note 前中断，因此 refs/notes/aigit 上还没有 c_pass 的 note。
    fs::remove_file(w.join("broken.txt")).unwrap();
    let r_land = lab.aigit_ok(&w, &["land"]);
    assert_eq!(r_land["entry"]["state"], "landed", "{r_land}");
    lab.settle();
    let c_pass = lab.main();

    let db = aigit_test::state::StateDb::open(&lab.test_state_dir()).unwrap();
    db.set_meta("last_tested", &c_pass).unwrap();
    db.set_meta("last_passed", &c_pass).unwrap();
    db.set_meta("pending_note_commit", &c_pass).unwrap();
    db.set_meta("pending_note_text", "tests: pass").unwrap();
    drop(db);

    // 补写之前，aigit status 还只能看到更早的 c_fail。
    let before = status_text(&lab, &w);
    assert!(
        before.contains(&c_fail[..8]) && before.contains("tests: fail"),
        "{before}"
    );

    // 唤醒 `_worker`（没有新提交，`last_tested == main`）：必须补刷 pending_note。
    let worker = lab.test_cmd(&["_worker"]);
    assert_eq!(worker.code, 0, "{} {}", worker.out, worker.err);
    assert_eq!(note(&lab, &c_pass), "tests: pass");

    let db = aigit_test::state::StateDb::open(&lab.test_state_dir()).unwrap();
    assert!(db.get_meta("pending_note_commit").unwrap().is_none());
    assert!(db.get_meta("pending_note_text").unwrap().is_none());
    drop(db);

    let after = status_text(&lab, &w);
    assert!(
        after.contains(&format!("主干 {} 上有说明：tests: pass", &c_pass[..8]))
            && !after.contains(&c_fail[..8])
            && !after.contains("tests: fail"),
        "recovered pass note must replace older fail in status:\n{after}"
    );
}

fn assert_fresh_in_part_mode_reruns_named_blocks_with_suite() {
    let lab = Lab::new("fresh-part-with-suite");
    let verdict = lab.root.join("verdict-a");
    let runs_a = lab.root.join("runs-a");
    let runs_b = lab.root.join("runs-b");
    fs::write(&verdict, "pass\n").unwrap();
    let cmd_a = format!(
        "echo run >> '{}'; if grep -q fail '{}'; then echo afail >&2; exit 1; fi",
        runs_a.display(),
        verdict.display()
    );
    let cmd_b = format!("echo run >> '{}'", runs_b.display());
    lab.git(&lab.repo(), &["config", "aigit-test.cmd", "true"]);
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.cmd", &cmd_a]);
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(&lab.repo(), &["config", "aigit-test.block.b.cmd", &cmd_b]);
    lab.git(&lab.repo(), &["config", "aigit-test.block.b.paths", "b/**"]);
    let main = lab.main();

    assert_eq!(lab.test_run(false)["passed"], true);
    let count = |p: &std::path::Path| fs::read_to_string(p).unwrap_or_default().lines().count();
    assert_eq!((count(&runs_a), count(&runs_b)), (1, 1));

    // External failure on the same main: `--fresh` must rerun named blocks `a` and `b`
    // rather than only running `@all` and emitting a false `tests: pass`.
    fs::write(&verdict, "fail\n").unwrap();
    let r_fail = lab.test_run_args(&["run", "--fresh", "--json"]);
    assert_eq!(r_fail["passed"], false, "{r_fail}");
    assert_eq!((count(&runs_a), count(&runs_b)), (2, 2));
    assert!(
        note(&lab, &main).ends_with("tests: fail\n- a：失败"),
        "{}",
        note(&lab, &main)
    );

    // Control: once external issue clears, `--fresh` reruns all blocks and restores `tests: pass`.
    fs::write(&verdict, "pass\n").unwrap();
    let r_pass = lab.test_run_args(&["run", "--fresh", "--json"]);
    assert_eq!(r_pass["passed"], true, "{r_pass}");
    assert_eq!((count(&runs_a), count(&runs_b)), (3, 3));
    assert!(
        note(&lab, &main).contains("tests: pass"),
        "{}",
        note(&lab, &main)
    );
}

fn assert_cold_auto_blocks_switch_never_caches_empty_key() {
    let lab = Lab::new("cold-auto-empty-key");
    let repo = lab.repo();
    let check_a = "if grep -q bad a/file.txt; then echo afail >&2; exit 1; fi";
    // Pathless named block `a` + scoped block `b`, without `aigit-readfs` (cold start).
    lab.git(&repo, &["config", "aigit-test.block.a.cmd", check_a]);
    lab.git(&repo, &["config", "aigit-test.block.b.cmd", "true"]);
    lab.git(&repo, &["config", "aigit-test.block.b.paths", "b/**"]);
    assert_eq!(lab.test_run(false)["passed"], true);

    // Enable `autoBlocks` on the SAME main (no read sets exist): `a` must cache on whole tree,
    // NEVER under an empty dependency set key.
    lab.git(&repo, &["config", "aigit-test.autoBlocks", "true"]);
    assert_eq!(lab.test_run(false)["passed"], true);

    // Temporarily remove `block.a`, land broken `a/file.txt` on `c1`, then re-add `block.a` on `c1`:
    // `ev.plan` evaluates `block.a` on `c1` and must NOT hit `c0`'s pass cache!
    lab.git(&repo, &["config", "--remove-section", "aigit-test.block.a"]);
    let w = lab.connect("w");
    let c1 = lab.land_file(&w, "a/file.txt", "bad\n");
    assert_eq!(lab.test_run(false)["passed"], true);

    lab.git(&repo, &["config", "aigit-test.block.a.cmd", check_a]);
    let r = lab.test_run(false);
    assert_eq!(
        r["passed"], false,
        "cold-start auto block hit stale empty cache: {r}"
    );
    assert_eq!(r["units"][0]["cached"], false, "{r}");
    assert!(
        note(&lab, &c1).ends_with("tests: fail\n- a：失败"),
        "{}",
        note(&lab, &c1)
    );

    // Control: fixing `a/file.txt` passes cleanly.
    let c2 = lab.land_file(&w, "a/file.txt", "ok\n");
    let r2 = lab.test_run(false);
    assert_eq!(r2["passed"], true, "{r2}");
    assert!(note(&lab, &c2).starts_with("tests: pass"));
}

#[test]
fn fresh_reruns_named_blocks_with_suite_and_cold_auto_blocks_avoid_empty_cache() {
    assert_fresh_in_part_mode_reruns_named_blocks_with_suite();
    assert_cold_auto_blocks_switch_never_caches_empty_key();
}
