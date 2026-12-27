use aigit_plugin_kit::testing::TestRepo;

#[test]
fn a_landing_is_on_each_directory_line_and_appears_once_on_the_parent() {
    let bin = env!("CARGO_BIN_EXE_aigit-line");
    let mut lab = TestRepo::new("aigit-line", "history", bin);
    lab.link_bin(bin, "aigit-line");
    lab.set_env("AIGIT_NO_RUNNER", "1");
    lab.write(&lab.repo, "project/one/a", "one\n");
    lab.write(&lab.repo, "project/two/b", "two\n");
    lab.git(&lab.repo, &["add", "."]);
    lab.git(&lab.repo, &["commit", "-qm", "initial"]);
    lab.init_aigit();
    let work = lab.connect("work");
    lab.write(&work, "project/one/a", "new one\n");
    lab.write(&work, "project/two/b", "new two\n");
    let landed = lab.aigit_raw(
        &work,
        &["land", "-m", "both"],
        &[("AIGIT_AGENT", "codex/session-one")],
        None,
    );
    assert_eq!(landed.code, 0, "{} {}", landed.out, landed.err);
    let commit = lab.main_commit();
    for scope in ["project", "project/one", "project/two"] {
        let line = lab.aigit(&work, &["line", scope]);
        let entries = line["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2, "{line}");
        assert_eq!(entries[0]["commit"], commit);
        assert_eq!(entries[0]["session"], "codex/session-one");
        assert!(entries[0]["change"].is_string());
        assert!(entries[1]["session"].is_null());
        assert_eq!(entries[0]["files"], if scope == "project" { 2 } else { 1 });
    }
    let one = lab.aigit(&work.join("project/one"), &["line", "--limit", "1"]);
    assert_eq!(
        one["entries"][0]["other_dirs"],
        serde_json::json!(["project/two"])
    );
    assert_eq!(one["entries"].as_array().unwrap().len(), 1);
    let file = lab.aigit(&work, &["line", "project/one/a", "--limit", "1"]);
    assert_eq!(
        file["entries"][0]["other_dirs"],
        serde_json::json!(["project/two"])
    );

    // A real landing made without an agent stamp still has a change record.
    let other = lab.connect("unstamped");
    lab.write(
        &other,
        "project/one/a",
        "third
",
    );
    lab.aigit(&other, &["land", "-m", "without agent"]);
    let line = lab.aigit(&other, &["line", "project/one", "--limit", "1"]);
    assert!(line["entries"][0]["change"].is_string());
    assert!(line["entries"][0]["session"].is_null());
}
