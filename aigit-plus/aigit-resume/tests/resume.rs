#![cfg(target_os = "linux")]
use aigit_plugin_kit::testing::{TestRepo, wait_for};
use std::fs;

#[test]
fn a_due_check_is_asked_again_without_a_new_landing_or_manual_retry() {
    let repo = TestRepo::new("resume", "queue", env!("CARGO_BIN_EXE_aigit-resume"));
    repo.link_bin(env!("CARGO_BIN_EXE_aigit-resume"), "aigit-resume");
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
    repo.init_aigit();
    let dir = repo.connect("work");
    let gate = repo.root.join("allow");
    repo.write_exec(
        repo.bin_dir.join("aigit-check"),
        &format!(
            r#"#!/bin/sh
cat >/dev/null
if test -e '{}'; then
    echo '{{"decision":"allow"}}'
else
    echo '{{"decision":"pending","reason":"later"}}'
fi
"#,
            gate.display()
        ),
    );
    repo.aigit(&repo.repo, &["plugin", "add", "check", "--pre-land"]);
    repo.config("aigit.reaskAfter", "1");
    repo.write(&dir, "new", "ready");
    let main = repo.main_commit();
    let entry = repo.aigit_raw(
        &dir,
        &["land", "--no-wait"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(entry.code, 0, "{entry:?}");
    repo.aigit(&repo.repo, &["queue", "run"]);
    assert_eq!(repo.main_commit(), main);
    fs::write(gate, "").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));
    repo.aigit(&repo.repo, &["resume", "run"]);
    wait_for("到期的检查重新询问并落地", || {
        repo.main_commit() != main
    });
    assert_eq!(repo.on_main("new"), "ready");
}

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
    assert_eq!(run("uninstall").json["changed"], false);
}
