//! Local test selection must be independent of the trunk worker and of peer worktrees.

use crate::common::{Lab, RunOut};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn local(lab: &Lab, dir: &Path, preview: bool) -> RunOut {
    let mut args = vec!["test", "local", "--json"];
    if preview {
        args.push("--plan");
    }
    lab.aigit_raw(dir, &args, &[("AIGIT_NO_RUNNER", "1")], None)
}

fn plan(lab: &Lab, dir: &Path) -> Value {
    let out = local(lab, dir, true);
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json["executed"], false, "{out:?}");
    out.json
}

fn result_path(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"])).join("aigit-test-local.json")
}

fn blocks(lab: &Lab) {
    for block in ["a", "b"] {
        lab.config(
            &format!("aigit-test.block.{block}.paths"),
            &format!("{block}/**"),
        );
        lab.config(&format!("aigit-test.block.{block}.cmd"), "exit 0");
    }
    lab.config("aigit-test.global", "global.cfg");
    lab.config("aigit-test.ignore", "docs/**");
}

#[test]
fn plans_unpublished_files_from_own_base_and_executes_at_worktree_root() {
    let lab = Lab::new("local-base");
    blocks(&lab);
    let log = lab.root.join("runs");
    let command = format!(
        r#"echo "$TMPDIR" >> '{}'; echo sample; test -f a/new.rs"#,
        log.display()
    );
    lab.config("aigit-test.block.a.cmd", &command);
    let w = lab.connect("local");
    let peer = lab.connect("peer");
    let base = lab.main();
    lab.config("aigit.follow", "false");
    let next = lab.land_file(&peer, "b/file.txt", "from peer\n");
    assert_ne!(next, base);
    assert_eq!(plan(&lab, &w)["reason"], "no_changes");
    lab.write(&w, "a/unpublished.rs", "// local");
    lab.git(&w, &["add", "a/unpublished.rs"]);
    lab.git(&w, &["commit", "-qm", "unpublished"]);
    lab.write(&w, "a/staged.rs", "// staged");
    lab.git(&w, &["add", "a/staged.rs"]);
    fs::remove_file(w.join("a/file.txt")).unwrap();
    lab.write(&w, "a/new.rs", "// new");
    lab.write(&w, "a/.gitignore", "ignored.rs\n");
    lab.write(&w, "a/ignored.rs", "// ignored");
    let index = lab.git(&w, &["ls-files", "-s"]);
    let p = plan(&lab, &w.join("a"));
    assert_eq!(p["base"], base, "{p}");
    assert_eq!(
        p["paths"],
        json!([
            "a/.gitignore",
            "a/file.txt",
            "a/new.rs",
            "a/staged.rs",
            "a/unpublished.rs"
        ])
    );
    assert_eq!(p["units"][0]["block"], "a");
    assert_eq!(p["units"][0]["cmd"], command);
    assert!(!log.exists());
    let saved = result_path(&lab, &w);
    assert!(!saved.exists());
    let run = local(&lab, &w.join("a"), false);
    assert_eq!(run.code, 0, "{run:?}");
    assert!(run.err.contains("sample"));
    assert_eq!(run.json["passed"], true);
    assert_eq!(run.json["units"][0]["passed"], true);
    let tmp = fs::read_to_string(log).unwrap();
    assert!(!Path::new(tmp.trim()).exists());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(saved).unwrap()).unwrap(),
        run.json
    );
    assert!(!result_path(&lab, &peer).exists());
    assert_eq!(lab.git(&w, &["ls-files", "-s"]), index);
    assert!(!lab.test_state_dir().join("state.db").exists());
    assert_eq!(lab.main(), next);
}

#[test]
fn skips_expensive_or_unknown_scopes_without_creating_a_success() {
    let lab = Lab::new("local-skip");
    let w = lab.connect("local");
    let log = lab.root.join("expensive");
    lab.config("aigit-test.cmd", &format!("echo all > '{}'", log.display()));
    lab.write(&w, "a/file.txt", "dirty");
    let skipped = |reason: &str| {
        assert_eq!(plan(&lab, &w)["reason"], reason);
        let run = local(&lab, &w, false);
        assert_eq!(run.code, 2, "{run:?}");
        assert_eq!(run.json["executed"], false);
        assert!(run.json["passed"].is_null());
        assert_eq!(run.json["reason"], reason);
        assert!(!result_path(&lab, &w).exists());
        assert!(!log.exists());
    };
    skipped("no_blocks");
    blocks(&lab);
    lab.config("aigit-test.autoBlocks", "true");
    skipped("insufficient_dependencies");
    lab.config("aigit-test.autoBlocks", "false");
    lab.write(&w, "global.cfg", "dirty");
    skipped("global");
    lab.write(&w, "global.cfg", "v1\n");
    lab.write(&w, "other.txt", "dirty");
    skipped("unmatched");
    lab.write(&w, "other.txt", "v1\n");
    lab.write(&w, "b/file.txt", "dirty");
    skipped("all_blocks");
    lab.write(&w, "b/file.txt", "ok\n");
    lab.write(&w, "a/file.txt", "ok\n");
    lab.write(&w, "docs/guide.md", "ignored");
    skipped("ignored");
}

#[test]
fn reruns_last_own_landing_after_sync_without_turning_a_local_failure_into_a_trunk_failure() {
    let lab = Lab::new("local-clean");
    blocks(&lab);
    lab.config("aigit-test.block.a.cmd", "test -z \"$FAIL_LOCAL\"");
    let w = lab.connect("local");
    let peer = lab.connect("peer");
    let landed = lab.land_file(&w, "a/file.txt", "new");
    lab.land_file(&peer, "b/file.txt", "other");
    lab.aigit_ok(&w, &["sync"]);
    assert_eq!(lab.test_run(false)["passed"], true);
    let old = lab.test_status();
    let old_notes = lab.git(&w, &["rev-parse", "refs/notes/aigit"]);
    let p = plan(&lab, &w);
    assert_eq!(p["landing"], landed, "{p}");
    assert_eq!(p["paths"], json!(["a/file.txt"]));
    let run = lab.aigit_raw(
        &w,
        &["test", "local", "--json"],
        &[("FAIL_LOCAL", "1")],
        None,
    );
    assert_eq!(run.code, 1, "{run:?}");
    assert_eq!(run.json["passed"], false);
    assert_eq!(run.json["units"][0]["passed"], false);
    assert_eq!(run.json["executed"], true);
    let passed = local(&lab, &w, false);
    assert_eq!(passed.code, 0, "{passed:?}");
    assert_ne!(run.json["run_id"], passed.json["run_id"]);
    assert_eq!(lab.git(&w, &["rev-parse", "refs/notes/aigit"]), old_notes);
    let new = lab.test_status();
    for key in [
        "last_tested",
        "last_passed",
        "failures",
        "held",
        "alarms",
        "history",
    ] {
        assert_eq!(old[key], new[key], "{key}");
    }
    assert!(lab.agent_log().is_empty());
}

#[test]
fn automatic_blocks_consider_unpublished_graph_and_recorded_reads() {
    use aigit_test::readset::Touched;
    use aigit_test::state::StateDb;

    let lab = Lab::new("local-deps");
    let w = lab.connect("local");
    lab.write(&w, "a/Cargo.toml", "[package]\nname = \"a\"\n");
    lab.write(&w, "a/lib.rs", "pub fn api() -> i32 { from_local() }\n");
    lab.land_file(&w, "b/lib.rs", "pub fn b() {}\n");
    lab.config("aigit-test.autoBlocks", "true");
    for name in ["a", "b"] {
        lab.config(&format!("aigit-test.block.{name}.cmd"), "exit 0");
        lab.config(
            &format!("aigit-test.block.{name}.paths"),
            &format!("{name}/lib.rs"),
        );
    }
    assert_eq!(lab.test_run(false)["passed"], true);
    let db = StateDb::open(&lab.test_state_dir()).unwrap();
    for name in ["a", "b"] {
        let reads = Touched {
            seen: [format!("{name}/lib.rs")].into(),
            missing: [format!("data/{name}.rs")].into(),
        };
        db.add_reads(&format!("block:{name}"), &reads).unwrap();
    }
    drop(db);
    let index = lab.git(&w, &["ls-files", "-s"]);
    lab.write(&w, "a/helper.rs", "pub fn from_local() -> i32 { 1 }\n");
    let p = plan(&lab, &w);
    assert_eq!(p["units"][0]["block"], "a", "{p}");
    assert_eq!(index, lab.git(&w, &["ls-files", "-s"]));
    fs::remove_file(w.join("a/helper.rs")).unwrap();
    lab.write(&w, "data/b.rs", "pub fn extra() {}\n");
    assert_eq!(plan(&lab, &w)["units"][0]["block"], "b");
    lab.write(&w, "data/b.rs", "fn broken(\n");
    assert_eq!(plan(&lab, &w)["reason"], "unknown_dependency");
}

#[test]
fn without_blocks_a_cargo_workspace_is_narrowed_to_the_changed_packages() {
    let lab = Lab::new("local-packages");
    let w = lab.connect("local");
    lab.write(
        &w,
        "Cargo.toml",
        "[workspace]\nmembers = [\"one\", \"two\"]\n",
    );
    for (name, tables) in [
        ("one", ""),
        ("two", "[dependencies]\none.path = \"../one\"\n"),
    ] {
        let manifest = format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\n{tables}");
        lab.write(&w, &format!("{name}/Cargo.toml"), &manifest);
        lab.write(&w, &format!("{name}/src/lib.rs"), "");
    }
    lab.land_file(&w, "guide.md", "");
    let log = lab.root.join("runs");
    lab.config(
        "aigit-test.packagesCmd",
        &format!("echo {{packages}} >> '{}'", log.display()),
    );

    lab.write(&w, "one/src/lib.rs", "// changed");
    let p = plan(&lab, &w);
    assert_eq!(p["packages"]["changed"], json!(["one"]), "{p}");
    assert_eq!(p["packages"]["affected"][0]["package"], "two", "{p}");
    assert_eq!(p["packages"]["affected"][0]["why"], "depends_on", "{p}");
    assert_eq!(p["reason"], Value::Null, "{p}");
    assert_eq!(local(&lab, &w, false).code, 0);
    let all = lab.aigit_raw(&w, &["test", "local", "--affected"], &[], None);
    assert_eq!(all.code, 0, "{all:?}");
    assert_eq!(fs::read_to_string(&log).unwrap(), "-p one\n-p one -p two\n");

    // Nothing of its own to test, and nobody reads the file.
    lab.write(&w, "one/src/lib.rs", "");
    lab.write(&w, "guide.md", "more");
    assert_eq!(plan(&lab, &w)["reason"], "ignored");
}

#[test]
fn go_library_changes_reach_importers_and_their_rust_tests() {
    let lab = Lab::new("local-go");
    let w = lab.connect("local");
    let write = |path, contents| lab.write(&w, path, contents);
    write("go.mod", "module example.org/demo\n");
    write("kit/kit.go", "package kit\n");
    write(
        "middle/lib.go",
        "package middle\nimport _ \"example.org/demo/kit\"\n",
    );
    write(
        "tool/main.go",
        "package main\nimport _ \"example.org/demo/middle\"\nfunc main() {}\n",
    );
    write(
        "other/lib_test.go",
        "package other_test\nimport _ \"example.org/demo/kit\"\n",
    );
    write(
        "Cargo.toml",
        concat!(
            "[package]\nname = \"suite\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
            "[[test]]\nname = \"external\"\npath = \"tool/tests/all.rs\"\n"
        ),
    );
    write("src/lib.rs", "");
    write("tool/tests/all.rs", "fn start() { run(\"tool\") }");
    lab.land_file(&w, "guide.md", "");
    write("kit/kit.go", "package kit\n// changed\n");
    let p = plan(&lab, &w);
    assert_eq!(
        p["packages"]["changed"],
        json!(["example.org/demo/kit"]),
        "{p}"
    );
    assert_eq!(
        p["packages"]["affected"],
        json!([
            {"package":"example.org/demo/middle","why":"depends_on","of":"example.org/demo/kit"},
            {"package":"example.org/demo/other","why":"depends_on","of":"example.org/demo/kit"},
            {"package":"example.org/demo/tool","why":"depends_on","of":"example.org/demo/middle"},
            {"package":"suite","why":"starts","of":"tool"}
        ]),
        "{p}"
    );
    assert_eq!(p["units"][0]["cmd"], "go test example.org/demo/kit", "{p}");
    let all = lab.aigit_raw(
        &w,
        &["test", "local", "--plan", "--affected", "--json"],
        &[],
        None,
    );
    assert_eq!(
        all.json["units"][1]["cmd"], "cargo test -p suite",
        "{all:?}"
    );
    write("kit/kit.go", "package kit\n");
    write(
        "tool/tests/all.rs",
        "fn start() { run(\"tool\") } // changed",
    );
    assert_eq!(plan(&lab, &w)["packages"]["changed"], json!(["suite"]));
}
