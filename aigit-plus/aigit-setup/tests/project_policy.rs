mod common;

use aigit_plugin_kit::testing::build_bin;
use common::{Env, SETUP_BIN};
use std::fs;
use std::path::Path;

#[test]
fn committed_policy_is_reinstalled_after_purge_and_checks_landing() {
    let env = Env::empty("project-policy");
    let repo = &env.repo;
    let dir = &repo.repo;
    repo.link_bin(
        build_bin(Path::new(SETUP_BIN), "aigit-test", "aigit-test"),
        "aigit-test",
    );
    repo.write(
        dir,
        ".aigit/setup.json",
        r#"{"pre_land":["rustfmt","buildcheck"],"test_command":"true"}"#,
    );
    for name in ["rustfmt", "buildcheck"] {
        repo.write(
            dir,
            &format!(".aigit/checks/{name}.sh"),
            &format!("#!/bin/sh\nprintf '%s\\n' '{name}' >> \"$AIGIT_DIR/check-order\"\n"),
        );
    }
    repo.git(dir, &["add", ".aigit"]);
    env.commit_init();
    // Installing should read the committed policy even with uncommitted changes in the checkout.
    repo.write(dir, ".aigit/setup.json", "uncommitted");
    let preview = env.setup(&["--only", "test", "--dry-run"]);
    assert_eq!(preview.code, 0, "{} {}", preview.out, preview.err);
    assert!(
        preview.json["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| { step["id"] == "project-policy" && step["status"] == "planned" })
    );
    assert!(!repo.data_dir().exists());
    let setup = env.setup(&["--only", "test"]);
    assert_eq!(setup.code, 0, "{} {}", setup.out, setup.err);
    assert_eq!(
        repo.git(dir, &["config", "--get-all", "aigit.preLand"])
            .trim(),
        "rustfmt\nbuildcheck"
    );
    assert_eq!(repo.git(dir, &["config", "aigit-test.cmd"]).trim(), "true");
    let repeat = env.setup(&["--only", "test"]);
    assert_eq!(
        repeat.json["changed"], false,
        "{} {}",
        repeat.out, repeat.err
    );
    let checked = env.setup(&["--check", "--only", "test"]);
    assert_eq!(checked.code, 0, "{} {}", checked.out, checked.err);

    let removed = env.setup(&["--remove", "--purge"]);
    assert_eq!(removed.code, 0, "{} {}", removed.out, removed.err);
    assert!(!repo.data_dir().exists());
    assert_ne!(
        repo.git_try(dir, &["config", "--get", "aigit.preLand"])
            .code,
        0
    );
    let rebuilt = env.setup(&["--only", "test"]);
    assert_eq!(rebuilt.code, 0, "{} {}", rebuilt.out, rebuilt.err);
    assert_eq!(repo.git(dir, &["config", "aigit-test.cmd"]).trim(), "true");
    repo.git(dir, &["restore", ".aigit/setup.json"]);
    repo.write(dir, "README.md", "modify after rebuild\n");
    let landed = repo.aigit(dir, &["land"]);
    assert_eq!(landed["entry"]["state"], "landed");
    assert_eq!(
        fs::read_to_string(repo.data_dir().join("check-order")).unwrap(),
        "rustfmt\nbuildcheck\n"
    );
}
