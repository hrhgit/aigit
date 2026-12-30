//! Exercise the actual external command in isolated Git repositories.
use aigit_test_kit::TestRepo;
use serde_json::Value;

fn review_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-review")
}

fn repo(name: &str) -> TestRepo {
    let lab = TestRepo::new("aigit-review", name, review_bin());
    lab.link_bin(review_bin(), "aigit-review");
    lab
}

fn commit(lab: &TestRepo) {
    lab.git(&lab.repo, &["add", "-A"]);
    lab.git(&lab.repo, &["commit", "-qm", "snapshot"]);
}

fn findings(report: &Value, kind: &str) -> Vec<Value> {
    assert_eq!(report["ok"], true, "{report}");
    report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["kind"] == kind)
        .cloned()
        .collect()
}

#[test]
fn new_function_finds_old_rule_and_shows_the_exceptions_and_shared_call() {
    let lab = repo("new");
    lab.write(
        &lab.repo,
        "src/old.rs",
        r#"
fn ready(n: &Note) -> bool { n.ready }
fn list(n: &Note) -> bool {
    !n.done && ready(n) && n.visible
}
"#,
    );
    commit(&lab);
    lab.write(
        &lab.repo,
        "src/new file.rs",
        r#"
fn alarm(note: &Note) {
    let finished = note.done;
    if finished { return; }
    if !ready(note) { return; }
    if !note.todo { return; }
}
"#,
    );
    let status = || lab.git(&lab.repo, &["status", "--porcelain"]);
    let before = status();
    let report = lab.aigit(&lab.repo.join("src"), &["review"]);
    assert_eq!(report["mode"], "changes");
    let hits = findings(&report, "condition");
    assert_eq!(hits.len(), 1, "{report}");
    let hit = &hits[0];
    assert!(
        hit["shared_calls"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "ready"),
        "{hit}"
    );
    let sites = hit["sites"].as_array().unwrap();
    assert_eq!(sites.len(), 2);
    let site = |n: &str| sites.iter().find(|s| s["function"] == n).unwrap();
    assert_eq!(site("alarm")["changed"], true);
    assert_eq!(site("list")["changed"], false);
    assert_eq!(site("alarm")["path"], "src/new file.rs");
    assert_eq!(site("alarm")["evidence"][0]["line"], 3);
    assert_eq!(site("alarm")["extra"], serde_json::json!([".todo"]));
    assert_eq!(site("list")["extra"], serde_json::json!([".visible"]));
    assert_eq!(status(), before);
    let plain = lab.aigit_plain(&lab.repo, &["review"], &[], None);
    assert_eq!(plain.code, 0);
    assert!(
        plain.out.contains("src/new file.rs:3") && plain.out.contains("ready"),
        "{}",
        plain.out
    );
}

#[test]
fn default_filters_at_function_level_and_all_includes_unchanged_pairs() {
    let lab = repo("filter");
    let old = "fn list(n: &Note) -> bool { n.enabled && !n.closed }";
    lab.write(&lab.repo, "a.rs", old);
    lab.write(&lab.repo, "b.rs", &old.replace("list", "show"));
    commit(&lab);
    assert!(
        lab.aigit(&lab.repo, &["review"])["findings"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    lab.write(&lab.repo, "a.rs", &format!("fn other() {{}}\n{old}"));
    lab.git(&lab.repo, &["add", "a.rs"]);
    let changed = lab.aigit(&lab.repo, &["review"]);
    assert!(findings(&changed, "condition").is_empty(), "{changed}");
    let full = lab.aigit(&lab.repo, &["review", "--all"]);
    assert_eq!(full["mode"], "all");
    assert_eq!(findings(&full, "condition").len(), 1);
    assert_eq!(full, lab.aigit(&lab.repo, &["review", "--all"]));
    lab.write(
        &lab.repo,
        "a.rs",
        &old.replace("n.enabled", "n.enabled && n.visible"),
    );
    lab.git(&lab.repo, &["add", "a.rs"]);
    assert_eq!(
        findings(&lab.aigit(&lab.repo, &["review"]), "condition").len(),
        1
    );
}

#[test]
fn a_split_rule_retains_the_old_and_new_evidence() {
    let lab = repo("drift");
    let old = "fn first(x: &X) -> bool { x.valid && x.kind == 1 }";
    lab.write(&lab.repo, "a.rs", old);
    lab.write(&lab.repo, "b.rs", &old.replace("first", "second"));
    commit(&lab);
    let base = lab.git(&lab.repo, &["rev-parse", "HEAD"]);
    lab.write(&lab.repo, "a.rs", &old.replace("== 1", "== 2"));
    let report = lab.aigit(&lab.repo, &["review"]);
    let hits = findings(&report, "diverged");
    assert_eq!(hits.len(), 1, "{report}");
    let changed = &hits[0]["sites"][0];
    assert_eq!(changed["previous"][0]["code"], old);
    assert_eq!(changed["evidence"][0]["code"], old.replace("== 1", "== 2"));
    assert_eq!(report["base"], base);
    commit(&lab);
    let since = lab.aigit(&lab.repo, &["review", "--base", "HEAD^"]);
    assert_eq!(findings(&since, "diverged"), hits);
    let invalid = lab.aigit_raw(
        &lab.repo,
        &["review", "--base", "does-not-exist"],
        &[],
        None,
    );
    assert_ne!(invalid.code, 0);
    assert_eq!(invalid.json["error"], "no_commit");
}

#[test]
fn handles_initial_repo_ignores_tests_and_reports_incomplete_files() {
    let lab = repo("unborn");
    let code = "fn ok(n: &X) -> bool { n.good && n.ready }";
    lab.write(&lab.repo, "one.rs", code);
    lab.write(&lab.repo, ".gitignore", "generated/\n");
    lab.write(&lab.repo, "generated/not.rs", code);
    lab.write(&lab.repo, "tests/copy.rs", code);
    lab.write(
        &lab.repo,
        "two.rs",
        &format!("#[cfg(test)]\nmod checks {{ {code} }}"),
    );
    lab.write(&lab.repo, "bad.rs", "fn broken( {");
    lab.write(&lab.repo, "not-code.txt", code);
    let report = lab.aigit(&lab.repo, &["review"]);
    assert!(report["base"].is_null());
    assert!(findings(&report, "condition").is_empty());
    assert_eq!(report["skipped"][0]["path"], "bad.rs");
    assert_eq!(report["skipped"][0]["reason"], "parse_error");
    assert_eq!(report["stats"]["functions"], 1);
}

#[test]
fn same_file_runs_and_reordered_updates_keep_variable_identity() {
    let lab = repo("pieces");
    lab.write(
        &lab.repo,
        "lib.rs",
        r#"
fn save(s: &mut State, v: u32) {
    let n = prepare(v);
    s.total += n;
    s.count += 1;
    record(s);
}
fn finish(t: &mut State, value: u32) {
    let amount = prepare(value);
    t.total += amount;
    t.count += 1;
    record(t);
}
fn retry(u: &mut State, n: u32) {
    u.count += 1;
    log();
    u.total += n;
}
fn unrelated(x: &mut State,y: &mut State,n:u32) {
    x.count += 1;
    y.total += n;
}
"#,
    );
    let report = lab.aigit(&lab.repo, &["review", "--all"]);
    let runs = findings(&report, "statements");
    assert_eq!(runs.len(), 1, "{report}");
    assert_eq!(runs[0]["sites"][0]["evidence"][0]["line"], 3);
    assert_eq!(runs[0]["sites"][0]["evidence"][0]["end_line"], 6);
    let updates = findings(&report, "updates");
    assert_eq!(updates.len(), 1, "{report}");
    assert_eq!(updates[0]["sites"].as_array().unwrap().len(), 3);
    assert_eq!(updates[0]["shared"], serde_json::json!(["count", "total"]));
}

#[test]
fn an_existing_predicate_points_back_to_its_callers() {
    let lab = repo("reuse");
    lab.write(
        &lab.repo,
        "rules.rs",
        "pub fn eligible(x: &User) -> bool { x.active && x.verified }",
    );
    lab.write(
        &lab.repo,
        "worker.rs",
        "fn run(x: &User) { if rules::eligible(x) { send(x); } }",
    );
    commit(&lab);
    lab.write(
        &lab.repo,
        "api.rs",
        "fn submit(u: &User) { if u.active && u.verified && u.admin { submit_inner(u); } }",
    );
    let report = lab.aigit(&lab.repo, &["review"]);
    let hits = findings(&report, "condition");
    assert_eq!(hits.len(), 1);
    let helper = &hits[0]["sites"][1];
    assert_eq!(helper["function"], "eligible");
    assert_eq!(helper["callers"][0]["path"], "worker.rs");
    assert_eq!(helper["callers"][0]["line"], 1);
}

#[test]
fn local_callbacks_and_overloaded_names_do_not_count_as_shared_calls() {
    let lab = repo("overloads");
    for file in ["left", "right"] {
        lab.write(
            &lab.repo,
            &format!("{file}.rs"),
            &format!(
                r#"
fn check(s: &S) -> bool {{ s.live }}
fn {file}(s: &S, keep: impl Fn(&S)->bool) -> bool {{ keep(s) && s.live }}
fn other_{file}(s: &S) -> bool {{ check(s) && s.open && s.known }}
"#
            ),
        );
    }
    let hits = findings(&lab.aigit(&lab.repo, &["review", "--all"]), "condition");
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0]["shared_calls"], serde_json::json!([]));
    assert_eq!(hits[0]["shared"], serde_json::json!([".known", ".open"]));
}

#[test]
fn a_changed_committed_function_in_a_linked_worktree_uses_its_own_head() {
    let lab = repo("linked");
    let rule = "fn answer(x: &S) -> bool { x.ready && x.allowed }";
    lab.write(&lab.repo, "old.rs", rule);
    commit(&lab);
    let start = lab.git(&lab.repo, &["rev-parse", "HEAD"]);
    lab.git(&lab.repo, &["update-ref", "refs/aigit/main", &start]);
    let branch = lab.root.join("other");
    lab.git(
        &lab.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            branch.to_str().unwrap(),
        ],
    );
    lab.write(&branch, "copy.rs", &rule.replace("answer", "copy"));
    lab.git(&branch, &["add", "copy.rs"]);
    lab.git(&branch, &["commit", "-qm", "new rule"]);
    let verify = lab.aigit(&branch, &["review", "--base", "HEAD"]);
    assert_eq!(verify["base"], lab.git(&branch, &["rev-parse", "HEAD"]));
    assert!(findings(&verify, "condition").is_empty());
    let active = lab.aigit(&branch, &["review"]);
    assert_eq!(active["base"], start);
    assert_eq!(findings(&active, "condition").len(), 1);
    assert!(findings(&lab.aigit(&lab.repo, &["review"]), "condition").is_empty());
}

#[test]
fn editing_an_unrelated_statement_does_not_resurface_existing_evidence() {
    let lab = repo("unchanged");
    let old = r#"fn apply(n: &mut Note) -> bool {
    log(1);
    n.seen.clear();
    n.due.clear();
    n.visible && n.ready
}"#;
    lab.write(&lab.repo, "one.rs", old);
    lab.write(
        &lab.repo,
        "two.rs",
        &old.replace("apply", "list").replace("log(1);", ""),
    );
    commit(&lab);
    lab.write(
        &lab.repo,
        "one.rs",
        &old.replace("log(1);", "log(2);\n    log(3);"),
    );
    let report = lab.aigit(&lab.repo, &["review"]);
    assert_eq!(report["stats"]["changed_functions"], 1);
    assert_eq!(report["findings"], serde_json::json!([]), "{report}");
    let full = lab.aigit(&lab.repo, &["review", "--all"]);
    for kind in ["condition", "updates", "statements"] {
        assert_eq!(findings(&full, kind).len(), 1, "{full}");
    }
    lab.write(
        &lab.repo,
        "one.rs",
        &old.replace("n.ready", "n.ready\n        && n.active"),
    );
    let report = lab.aigit(&lab.repo, &["review"]);
    let hits = findings(&report, "condition");
    assert_eq!(hits.len(), 1, "{report}");
    assert_eq!(hits[0]["sites"][0]["extra"], serde_json::json!([".active"]));
    assert_eq!(hits[0]["sites"][0]["extra_evidence"][0]["line"], 6);
    assert!(findings(&report, "updates").is_empty());
}

#[test]
fn deleting_an_intervening_statement_creates_a_new_match() {
    let lab = repo("delete");
    let code = "fn save(s: &mut S) { s.ready = true; s.count += 1; }";
    lab.write(
        &lab.repo,
        "one.rs",
        &code.replace("s.count", "flush(); s.count"),
    );
    lab.write(&lab.repo, "two.rs", &code.replace("save", "finish"));
    commit(&lab);
    lab.write(&lab.repo, "one.rs", code);
    let report = lab.aigit(&lab.repo, &["review"]);
    assert_eq!(findings(&report, "statements").len(), 1, "{report}");
    assert!(findings(&report, "updates").is_empty(), "{report}");
}

#[test]
fn guard_that_returns_false_combines_with_tail_but_return_true_does_not() {
    let lab = repo("tail");
    lab.write(
        &lab.repo,
        "one.rs",
        r#"
fn enabled(n: &N) -> bool { n.live && n.ready }
fn two(n: &N) -> bool { if !n.live { return false; } n.ready }
fn unrelated(n: &N) -> bool { if !n.live { return true; } n.ready }
"#,
    );
    let report = lab.aigit(&lab.repo, &["review"]);
    let hits = findings(&report, "condition");
    assert_eq!(hits.len(), 1, "{report}");
    assert_eq!(hits[0]["sites"].as_array().unwrap().len(), 2);
    assert_eq!(hits[0]["sites"][1]["function"], "two");
}

#[test]
fn diverged_checks_the_other_rule_even_if_its_function_changed_elsewhere() {
    let lab = repo("unrelated");
    let code = "fn check(s: &S) -> bool {\n    log(1);\n    s.live && s.ready\n}";
    lab.write(&lab.repo, "one.rs", code);
    lab.write(&lab.repo, "two.rs", &code.replace("check", "submit"));
    commit(&lab);
    lab.write(&lab.repo, "one.rs", &code.replace(" && s.ready", ""));
    lab.write(
        &lab.repo,
        "two.rs",
        &code.replace("check", "submit").replace("log(1)", "log(2)"),
    );
    let report = lab.aigit(&lab.repo, &["review"]);
    let hits = findings(&report, "diverged");
    assert_eq!(hits.len(), 1, "{report}");
    assert_eq!(hits[0]["sites"][0]["changed"], true);
    assert_eq!(hits[0]["sites"][1]["changed"], false);
}

#[test]
fn changing_a_plain_if_retains_the_old_condition_and_the_remaining_test() {
    let lab = repo("if-drift");
    let code = "fn guard(s: &S) { if s.ready && s.visible { send(s); } }";
    lab.write(&lab.repo, "one.rs", code);
    lab.write(&lab.repo, "two.rs", &code.replace("guard", "submit"));
    commit(&lab);
    lab.write(&lab.repo, "one.rs", &code.replace(" && s.visible", ""));
    let report = lab.aigit(&lab.repo, &["review"]);
    let hits = findings(&report, "diverged");
    assert_eq!(hits.len(), 1, "{report}");
    assert_eq!(hits[0]["sites"][0]["previous"][0]["code"], code);
}

#[test]
fn only_merge_a_shorter_rule_when_every_site_is_already_covered() {
    let lab = repo("nested");
    let code = r#"fn valid(s: &S) -> bool {
    if !s.enabled { return false; }
    s.live && s.ready
}"#;
    lab.write(&lab.repo, "one.rs", code);
    lab.write(&lab.repo, "two.rs", &code.replace("valid", "list"));
    let hits = findings(&lab.aigit(&lab.repo, &["review", "--all"]), "condition");
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0]["shared"].as_array().unwrap().len(), 3);
    lab.write(
        &lab.repo,
        "three.rs",
        "fn peek(s: &S) -> bool { s.live && s.ready }",
    );
    let hits = findings(&lab.aigit(&lab.repo, &["review", "--all"]), "condition");
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert_eq!(hits[1]["sites"].as_array().unwrap().len(), 3);
}

#[test]
fn changes_to_call_inputs_count_and_multiline_expressions_show_the_value() {
    let lab = repo("call-input");
    let code = "fn test_one(n: &N) -> bool {\n    n.ready && allows(\n        n.owner,\n    )\n}";
    lab.write(&lab.repo, "a.rs", code);
    lab.write(&lab.repo, "b.rs", &code.replace("test_one", "test_two"));
    commit(&lab);
    lab.write(&lab.repo, "a.rs", &code.replace("owner", "viewer"));
    let hits = findings(&lab.aigit(&lab.repo, &["review"]), "condition");
    assert_eq!(hits.len(), 1, "{hits:?}");
    let evidence = hits[0]["sites"][0]["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 1, "{evidence:?}");
    assert_eq!(evidence[0]["end_line"], 4);
    assert!(evidence[0]["code"].as_str().unwrap().contains("n.viewer"));
}

#[path = "review/languages.rs"]
mod languages;
