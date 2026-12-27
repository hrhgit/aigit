//! Existing-center repair through `aigit setup`.

#[cfg(unix)]
use crate::common;
use crate::common::Env;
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
    assert_eq!(fs::read_to_string(&hook).unwrap(), damaged);
    assert_eq!(fs::read_to_string(backup).unwrap(), "user hook");

    // `--check` also detects `invalid`, `missing`, `outdated`, and passes `skipped` / `current`.
    let chk_invalid = env.setup(&["--check"]);
    assert_eq!(chk_invalid.code, 1, "{}", chk_invalid.out);
    assert_eq!(chk_invalid.json["main_hook"]["state"], "invalid");
    assert_eq!(chk_invalid.json["main_hook"]["ok"], false);
}

#[test]
fn check_and_dry_run_report_main_hook_states_with_strict_zero_writes() {
    let env = Env::new("main-hook-check-ro");
    let repo = &env.repo.repo;
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    let hook = repo.join(".git/hooks/post-commit");

    // 1. Healthy hook: omitted from `--check` JSON (matching `aigit status`).
    let clean = env.setup(&["--check"]);
    assert_eq!(clean.code, 0, "{}", clean.out);
    assert!(clean.json.get("main_hook").is_none(), "{}", clean.out);

    // 2. Diverge `main` branch from `refs/aigit/main` using plain git with hook disabled,
    //    then run `--dry-run` and `--check`: NEITHER may advance `refs/aigit/main`!
    env.repo
        .git(repo, &["config", "--local", "aigit.mainHook", "false"]);
    let before_trunk = env.repo.git(repo, &["rev-parse", "refs/aigit/main"]);
    env.repo.write(repo, "diverge.txt", "plain git commit\n");
    env.repo.git(repo, &["add", "diverge.txt"]);
    env.repo.git(repo, &["commit", "-qm", "diverge"]);
    let head = env.repo.git(repo, &["rev-parse", "HEAD"]);
    assert_ne!(head, before_trunk);

    let dry = env.setup(&["--only", "agent", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(
        env.repo.git(repo, &["rev-parse", "refs/aigit/main"]),
        before_trunk,
        "--dry-run must NOT align refs/aigit/main"
    );

    let chk = env.setup(&["--check"]);
    assert_eq!(chk.code, 0, "{}", chk.out);
    assert_eq!(
        env.repo.git(repo, &["rev-parse", "refs/aigit/main"]),
        before_trunk,
        "--check must NOT align refs/aigit/main"
    );

    // 3. Missing & outdated hooks fail `--check` without writing.
    let saved = fs::read(&hook).unwrap();
    fs::remove_file(&hook).unwrap();
    let chk_missing = env.setup(&["--check"]);
    assert_eq!(chk_missing.code, 1, "{}", chk_missing.out);
    assert_eq!(chk_missing.json["main_hook"]["state"], "missing");
    assert!(!hook.exists());

    fs::write(&hook, "#!/bin/sh\n# aigit-main-hook\nexit 0\n").unwrap();
    let chk_out = env.setup(&["--check"]);
    assert_eq!(chk_out.code, 1, "{}", chk_out.out);
    assert_eq!(chk_out.json["main_hook"]["state"], "outdated");

    // 4. `core.hooksPath` reports `skipped` with `ok: true` and passes `--check`.
    fs::write(&hook, &saved).unwrap();
    env.repo
        .git(repo, &["config", "--local", "core.hooksPath", ".githooks"]);
    let chk_skip = env.setup(&["--check"]);
    assert_eq!(chk_skip.code, 0, "{}", chk_skip.out);
    assert_eq!(chk_skip.json["main_hook"]["state"], "skipped");
    assert_eq!(chk_skip.json["main_hook"]["ok"], true);
    assert_eq!(chk_skip.json["main_hook"]["hooks_path"], ".githooks");
}

#[cfg(unix)]
#[test]
fn symlinked_current_bin_is_preserved_in_post_commit_across_upgrade() {
    use common::upgrade::UpgradeEnv;
    use std::os::unix::fs::symlink;

    let sym = UpgradeEnv::new("main-hook-symlink");
    let current = sym.repo.root.join("current");
    symlink(sym.v1_bin.parent().unwrap(), &current).unwrap();
    let cur_bin = current.join("bin");

    let r1 = sym.run_aigit(
        &cur_bin,
        &sym.repo.repo,
        &["setup", "--only", "agent", "--json"],
    );
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    let hook = sym.repo.repo.join(".git/hooks/post-commit");
    let script = fs::read_to_string(&hook).unwrap();
    let stable_aigit = cur_bin.join("aigit").display().to_string();
    assert!(
        script.contains(&stable_aigit),
        "post-commit should embed stable symlink {stable_aigit}:\n{script}"
    );

    fs::remove_file(&current).unwrap();
    symlink(sym.v2_bin.parent().unwrap(), &current).unwrap();

    let chk = sym.run_aigit(
        &cur_bin,
        &sym.repo.repo,
        &["setup", "--only", "agent", "--check", "--json"],
    );
    assert_eq!(chk.code, 0, "{} {}", chk.out, chk.err);
    assert!(chk.json.get("main_hook").is_none(), "{}", chk.out);
    let r2 = sym.run_aigit(
        &cur_bin,
        &sym.repo.repo,
        &["setup", "--only", "agent", "--json"],
    );
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(r2.json["changed"], false, "{}", r2.out);
}
