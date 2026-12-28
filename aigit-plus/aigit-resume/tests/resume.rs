#![cfg(target_os = "linux")]
use aigit_plugin_kit::testing::TestRepo;
use std::fs;

#[test]
fn timer_runs_all_registered_checks_even_if_one_fails() {
    let repo = TestRepo::new("resume", "timer", env!("CARGO_BIN_EXE_aigit-resume"));
    repo.link_bin(env!("CARGO_BIN_EXE_aigit-resume"), "aigit-resume");
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
    repo.init_aigit();
    let cfg = repo.root.join("xdg");
    let env = [("XDG_CONFIG_HOME", cfg.to_str().unwrap())];
    repo.write_exec(
        repo.bin_dir.join("systemctl"),
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$XDG_CONFIG_HOME/operations"
"#,
    );
    let run = |arg| repo.aigit_raw(&repo.repo, &["resume", arg], &env, None);
    let installed = run("install");
    assert_eq!(installed.code, 0, "{installed:?}");
    let log = fs::read_to_string(cfg.join("operations")).unwrap();
    assert!(
        log.contains("enable --now aigit-resume-") && log.contains(".timer"),
        "{log}"
    );
    assert_eq!(run("install").json["changed"], false);
    repo.config("aigit.resume.broken", "v1");
    repo.config("aigit.resume.work", "v1");
    repo.write_exec(
        repo.bin_dir.join("aigit-work"),
        r#"#!/bin/sh
test "$1" = _resume && touch checked
"#,
    );
    let failed = run("run");
    assert_eq!(failed.json["error"], "resume", "{failed:?}");
    assert!(repo.repo.join(".git/checked").exists());
    repo.git(&repo.repo, &["config", "--unset", "aigit.resume.broken"]);
    assert_eq!(run("run").code, 0);
    assert_eq!(run("uninstall").code, 0);
    assert_eq!(fs::read_dir(cfg.join("systemd/user")).unwrap().count(), 0);
}
