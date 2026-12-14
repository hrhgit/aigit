//! Existing-center repair through `aigit setup`.

mod common;

use common::Env;
use std::fs;

fn step_status<'a>(json: &'a serde_json::Value, id: &str) -> Option<&'a str> {
    json["steps"]
        .as_array()?
        .iter()
        .find(|step| step["id"].as_str() == Some(id))
        .and_then(|step| step["status"].as_str())
}

#[test]
fn setup_repairs_an_outdated_main_checkout_hook() {
    let env = Env::new("main-hook-refresh");
    let first = env.setup(&[]);
    assert_eq!(first.code, 0, "{} {}", first.out, first.err);
    let hook = env.repo.repo.join(".git/hooks/post-commit");
    let current = fs::read_to_string(&hook).unwrap();
    let stale =
        "#!/bin/sh\n# aigit-main-hook\n# stale wrapper from an older installation\nexit 0\n";
    fs::write(&hook, stale).unwrap();
    let status = || env.repo.aigit(&env.repo.repo, &["status", "--no-plugins"]);
    assert_eq!(status()["main_hook"]["state"], "outdated");
    let preview = env.setup(&["--dry-run"]);
    assert_eq!(step_status(&preview.json, "init"), Some("planned"));
    assert_eq!(fs::read_to_string(&hook).unwrap(), stale);

    let repaired = env.setup(&[]);
    assert_eq!(repaired.code, 0, "{} {}", repaired.out, repaired.err);
    assert_eq!(repaired.json["changed"], true);
    assert_eq!(step_status(&repaired.json, "init"), Some("done"));
    assert_eq!(fs::read_to_string(&hook).unwrap(), current);
    assert!(status()["main_hook"].is_null());

    let rerun = env.setup(&[]);
    assert_eq!(rerun.code, 0, "{} {}", rerun.out, rerun.err);
    assert_eq!(rerun.json["changed"], false);
    assert_eq!(step_status(&rerun.json, "init"), Some("skip"));
}

#[test]
fn setup_reinstalls_a_missing_hook_and_restores_executable_mode() {
    let env = Env::new("main-hook-missing");
    let repo = &env.repo.repo;
    let hook = repo.join(".git/hooks/post-commit");
    let status = || env.repo.aigit(repo, &["status", "--no-plugins"]);
    env.repo.aigit(repo, &["init"]);
    let current = fs::read(&hook).unwrap();
    fs::remove_file(&hook).unwrap();
    assert_eq!(status()["main_hook"]["state"], "missing");
    assert_eq!(env.setup(&[]).code, 0);
    assert_eq!(fs::read(&hook).unwrap(), current);
    fs::remove_file(&hook).unwrap();
    fs::write(&hook, &current).unwrap();
    if !cfg!(windows) {
        assert_eq!(status()["main_hook"]["state"], "outdated");
        assert_eq!(env.setup(&[]).json["changed"], true);
    }
    assert!(status()["main_hook"].is_null());
}

#[test]
fn invalid_chain_is_reported_and_preserved() {
    let env = Env::new("main-hook-chain");
    let repo = &env.repo.repo;
    let hook = repo.join(".git/hooks/post-commit");
    let backup = repo.join(".git/hooks/post-commit.aigit-orig");
    fs::write(&hook, "user hook").unwrap();
    env.repo.aigit(repo, &["init"]);
    let damaged = "#!/bin/sh\n# aigit-main-hook\norig=broken\n";
    fs::write(&hook, damaged).unwrap();
    let status = env.repo.aigit(repo, &["status", "--no-plugins"]);
    assert_eq!(status["main_hook"]["state"], "invalid");
    let result = env.setup(&[]);
    assert_ne!(result.code, 0);
    assert_eq!(step_status(&result.json, "init"), Some("failed"));
    assert_eq!(fs::read_to_string(hook).unwrap(), damaged);
    assert_eq!(fs::read_to_string(backup).unwrap(), "user hook");
}
