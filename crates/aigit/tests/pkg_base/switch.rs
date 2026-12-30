use super::*;

struct Lab {
    home: TempDir,
    repo: PathBuf,
    root: PathBuf,
}

impl Lab {
    fn new() -> Self {
        let home = TempDir::new().unwrap();
        let repo = home.path().join("repo");
        let root = home.path().join(".local/aigit");
        init_git_repo(home.path(), &repo);
        let lab = Self { home, repo, root };
        lab.ok(&["init"]);
        lab
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> (i32, Value) {
        let out = Command::new(aigit_bin())
            .current_dir(&self.repo)
            .args(args)
            .arg("--json")
            .env("HOME", self.home.path())
            .env("AIGIT_INSTALL_ROOT", &self.root)
            .env("GIT_CONFIG_GLOBAL", self.home.path().join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs(env.iter().copied())
            .output()
            .unwrap();
        (
            out.status.code().unwrap(),
            serde_json::from_slice(&out.stdout).unwrap_or(Value::Null),
        )
    }

    fn ok(&self, args: &[&str]) -> Value {
        let (code, result) = self.run(args, &[]);
        assert_eq!(code, 0, "{args:?}: {result}");
        result
    }

    fn stage(&self, version: &str, daemon: bool, script: &str) {
        write_unit_dir(
            &self.repo.join(version),
            &UnitDef {
                id: "demo",
                version,
                daemon,
                target: TARGET,
                requires: vec![],
                points: vec!["status"],
                script_body: script.into(),
                skill_text: None,
            },
        );
    }

    fn install(&self, version: &str) {
        self.stage(version, false, &version_script("demo", version));
        self.ok(&["plugins", "apply", "--from", version]);
    }
}

#[test]
fn handoff_keeps_pause_and_retries_lost_service_on_same_apply() {
    let lab = Lab::new();
    let script = r#"
case "$1" in
  start|stop) echo "$1" >> unexpected; git config aigit-multi.paused false; exit 1;;
  install) echo '{"ok":true}';;
  status)
    if [ -e alive ]; then
      echo '{"running":true,"daemon_outdated":false}'
    elif [ -e busy ]; then
      echo '{"running":true,"daemon_outdated":true}'
    else
      echo '{"running":false,"installed":true,"daemon_outdated":false}'
    fi;;
  _tick) echo tick >> ticks; test -e fixed && touch alive;;
esac
"#;
    lab.stage(
        "1.0.0",
        true,
        "echo '{\"running\":true,\"daemon_outdated\":false}'",
    );
    lab.ok(&["plugins", "apply", "--from", "1.0.0"]);
    lab.ok(&["plugin", "add", "demo", "--status"]);
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(&lab.repo)
            .args(args)
            .output()
            .unwrap()
    };
    assert!(
        git(&["config", "aigit-multi.paused", "true"])
            .status
            .success()
    );
    lab.stage("1.0.1", true, script);
    let args = ["plugins", "apply", "--from", "1.0.1"];
    let (code, result) = lab.run(&args, &[]);
    assert_eq!(code, 3, "{result}");
    assert_eq!(result["ok"], false);
    assert_eq!(result["error"], "repo_alignment");
    assert_eq!(result["installed"], true);
    assert_eq!(
        fs::read_to_string(lab.repo.join("ticks")).unwrap(),
        "tick\n"
    );
    fs::write(lab.repo.join("fixed"), "").unwrap();
    let retry = lab.ok(&args);
    assert_eq!(retry["changed"], false);
    assert_eq!(retry["repos"]["synced"][0]["plugins"][0]["restarted"], true);
    fs::rename(lab.repo.join("alive"), lab.repo.join("busy")).unwrap();
    lab.stage("1.0.2", true, script);
    let busy = lab.ok(&["plugins", "apply", "--from", "1.0.2"]);
    assert_eq!(
        busy["repos"]["synced"][0]["plugins"][0]["handoff_pending"],
        true
    );
    assert!(!lab.repo.join("unexpected").exists());
    assert_eq!(git(&["config", "aigit-multi.paused"]).stdout, b"true\n");
    assert_eq!(
        fs::read_to_string(lab.repo.join("ticks")).unwrap(),
        "tick\ntick\n"
    );
}

#[test]
fn package_use_reads_every_registration_and_honors_the_effective_program() {
    for (key, value) in [
        ("aigit.preLand", "demo"),
        ("aigit.onEvent", "demo"),
        ("aigit.daemon.demo", "v1"),
    ] {
        let lab = Lab::new();
        lab.install("1.0.0");
        let set = |key: &str, value: &str| {
            let out = Command::new("git")
                .current_dir(&lab.repo)
                .args(["config", "--local", key, value])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        set(key, value);
        let remove = ["plugins", "remove", "demo", "--dry-run"];
        let (code, refusal) = lab.run(&remove, &[]);
        assert_eq!(code, 1, "{key}: {refusal}");
        assert_eq!(refusal["error"], "plugin_in_use", "{key}: {refusal}");
        fs::write(
            lab.home.path().join("gitconfig"),
            "[aigit \"demo\"]\nprogram = user-program\n",
        )
        .unwrap();
        lab.ok(&remove);
        set("aigit.demo.program", "");
        assert_eq!(lab.run(&remove, &[]).1["error"], "plugin_in_use");
    }
}

#[test]
fn remove_and_batch_rollback_require_explicit_repo_uninstall() {
    for operation in [
        vec!["plugins", "remove", "demo"],
        vec!["plugins", "rollback"],
    ] {
        let lab = Lab::new();
        lab.stage(
            "1.0.0",
            false,
            r#"
if [ "$1" = uninstall ]; then
  touch called
  test -e allow || exit 1
fi
echo '{"ok":true}'
"#,
        );
        lab.ok(&["plugins", "apply", "--from", "1.0.0"]);
        lab.ok(&["plugin", "add", "demo", "--status"]);
        let (code, refusal) = lab.run(&operation, &[]);
        assert_eq!(code, 1);
        assert_eq!(refusal["error"], "plugin_in_use");
        assert_eq!(refusal["data"]["repos"][0]["id"], "demo");
        assert!(!lab.repo.join("called").exists());
        let mut explicit = operation;
        explicit.push("--uninstall-repos");
        assert_eq!(lab.run(&explicit, &[]).0, 1);
        assert!(lab.repo.join("called").exists());
        assert!(lab.root.join("bin/aigit-demo").is_file());
        fs::write(lab.repo.join("allow"), "").unwrap();
        lab.ok(&explicit);
        assert!(!lab.root.join("bin/aigit-demo").exists());
        for key in ["aigit.demo.registered", "aigit.status"] {
            let out = Command::new("git")
                .current_dir(&lab.repo)
                .args(["config", "--local", "--get-all", key])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(1), "{key}");
        }
    }
}

#[test]
fn replacing_a_running_entry_keeps_the_old_process_and_starts_the_new_binary() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let lab = Lab::new();
    let name = format!("aigit-demo{}", std::env::consts::EXE_SUFFIX);
    for (version, marker) in [("1.0.0", "old"), ("1.0.1", "new")] {
        lab.stage(version, false, "");
        let src = lab.repo.join("demo.rs");
        fs::write(
            &src,
            format!(
                r#"fn main() {{
            println!("{marker}");
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
            println!("{marker}");
        }}"#
            ),
        )
        .unwrap();
        let result = Command::new("rustc")
            .arg(&src)
            .arg("-o")
            .arg(lab.repo.join(version).join("bin").join(&name))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let apply = |version: &str| lab.ok(&["plugins", "apply", "--from", version, "--no-repos"]);
    apply("1.0.0");
    let entry = lab.root.join("bin").join(&name);
    let mut old = Command::new(&entry)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let mut output = BufReader::new(old.stdout.take().unwrap());
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "old");
    apply("1.0.1");
    let new = Command::new(&entry).stdin(Stdio::null()).output().unwrap();
    assert_eq!(String::from_utf8(new.stdout).unwrap().trim(), "new\nnew");
    assert!(old.try_wait().unwrap().is_none());
    drop(old.stdin.take());
    line.clear();
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "old");
    assert!(old.wait().unwrap().success());
    lab.ok(&["plugins", "rollback", "--no-repos"]);
    lab.ok(&["plugins", "check"]);
}

#[test]
fn interrupted_switch_and_rollback_recover_entries_state_and_tx() {
    let lab = Lab::new();
    lab.install("1.0.0");
    let first = fs::read(lab.root.join("tx.json")).unwrap();
    lab.stage("1.0.1", false, "echo next");
    let apply = ["plugins", "apply", "--from", "1.0.1"];
    let interrupt = [("AIGIT_PKG_EXIT_AFTER", "tx.json")];
    assert_eq!(lab.run(&apply, &interrupt).0, 86);
    assert_ne!(fs::read(lab.root.join("tx.json")).unwrap(), first);
    assert_eq!(lab.run(&apply, &[("AIGIT_PKG_FAIL_SWITCH", "demo")]).0, 1);
    assert_eq!(fs::read(lab.root.join("tx.json")).unwrap(), first);
    assert!(!lab.root.join("plugins/demo/1.0.1").exists());
    lab.ok(&apply);
    let rollback = ["plugins", "rollback"];
    assert_eq!(lab.run(&rollback, &interrupt).0, 86);
    assert!(!lab.root.join("tx.json").exists());
    lab.ok(&rollback);
    assert_eq!(
        lab.ok(&["plugins", "check"])["units"][0]["version"],
        "1.0.0"
    );
    assert_eq!(
        fs::read(lab.root.join("bin/aigit-demo")).unwrap(),
        fs::read(lab.repo.join("1.0.0/bin/aigit-demo")).unwrap()
    );
}

#[test]
fn repairs_only_owned_entries_and_collects_unmodified_old_versions() {
    let lab = Lab::new();
    lab.install("1.0.0");
    let dir = lab.root.join("plugins/demo");
    let stable = lab.root.join("bin/aigit-demo");
    let modified = dir.join("1.0.0/user");
    fs::write(&modified, "mine").unwrap();
    fs::create_dir(dir.join(".stage-abandoned")).unwrap();
    for i in 1..8 {
        lab.install(&format!("1.0.{i}"));
    }
    assert!(!dir.join(".stage-abandoned").exists());
    assert_eq!(fs::read_to_string(modified).unwrap(), "mine");
    for i in 1..8 {
        assert_eq!(dir.join(format!("1.0.{i}")).exists(), i >= 5);
    }
    let state: Value =
        serde_json::from_slice(&fs::read(dir.join("current.json")).unwrap()).unwrap();
    assert_eq!(state["history"], json!(["1.0.5", "1.0.6", "1.0.7"]));
    let args = ["plugins", "apply", "--from", "1.0.7"];
    platform::install_entrypoint(&dir.join("1.0.6/bin/aigit-demo"), &stable).unwrap();
    assert!(lab.ok(&args)["changed"] == true);
    lab.ok(&["plugins", "check"]);
    fs::remove_file(&stable).unwrap();
    lab.ok(&args);
    assert!(stable.is_file());
    fs::remove_file(&stable).unwrap();
    fs::write(&stable, "mine").unwrap();
    for action in [
        &args[..],
        &["plugins", "remove", "demo"],
        &["plugins", "rollback"],
    ] {
        assert_eq!(lab.run(action, &[]).0, 1);
        assert_eq!(fs::read(&stable).unwrap(), b"mine");
    }
}

#[test]
fn retry_realigns_unchanged_plugin_and_skips_global_daemon() {
    let lab = Lab::new();
    lab.install("1.0.0");
    lab.ok(&["plugin", "add", "demo", "--status"]);
    lab.stage(
        "1.0.1",
        false,
        r#"
if [ "$1" = install ]; then
  if [ ! -e ready ]; then echo '{"ok":false,"error":"config"}'; exit 1; fi
  touch aligned
fi
echo '{"ok":true}'
"#,
    );
    let args = ["plugins", "apply", "--from", "1.0.1"];
    let (code, result) = lab.run(&args, &[]);
    assert_eq!(code, 3, "{result}");
    assert_eq!(result["error"], "repo_alignment");
    assert_eq!(lab.ok(&["plugins", "list"])["units"][0]["version"], "1.0.1");
    fs::write(lab.repo.join("ready"), "").unwrap();
    assert_eq!(lab.ok(&args)["changed"], false);
    assert!(lab.repo.join("aligned").exists());

    for version in ["2.0.0", "2.0.1"] {
        write_unit_dir(
            &lab.repo.join(version),
            &UnitDef {
                id: "daemon",
                version,
                daemon: false,
                target: TARGET,
                requires: vec![],
                points: vec![],
                script_body: "touch global-called\nexit 1".into(),
                skill_text: None,
            },
        );
        lab.ok(&["plugins", "apply", "--from", version]);
        lab.ok(&["plugin", "add", "daemon", "--status"]);
    }
    assert!(!lab.repo.join("global-called").exists());
}

#[test]
fn interrupted_forced_replacement_restores_original_directory() {
    let lab = Lab::new();
    lab.install("1.0.0");
    let bin = lab.root.join("bin/aigit-demo");
    let original = fs::read(&bin).unwrap();
    lab.stage("1.0.0", false, "echo replacement");
    let apply = ["plugins", "apply", "--force", "--from", "1.0.0"];
    let interrupt = [("AIGIT_PKG_EXIT_AFTER", "aigit-demo")];
    assert_eq!(lab.run(&apply, &interrupt).0, 86);
    assert_ne!(fs::read(&bin).unwrap(), original);
    lab.ok(&["plugins", "apply", "--from", "1.0.0"]);
    assert_eq!(fs::read(&bin).unwrap(), original);
    lab.ok(&["plugins", "check"]);
}

#[test]
fn uninstall_keeps_program_until_service_has_stopped() {
    let lab = Lab::new();
    lab.stage(
        "1.0.0",
        true,
        r#"
case "$1" in
  status)
    if [ -e stopped ]; then echo '{"ok":true,"running":false}'
    else echo '{"ok":true,"running":true}'; fi;;
  uninstall)
    if [ -e allow ]; then touch stopped; fi
    echo '{"ok":true}';;
esac
"#,
    );
    lab.ok(&["plugins", "apply", "--from", "1.0.0"]);
    lab.ok(&["plugin", "add", "demo", "--status"]);
    let command = ["plugins", "remove", "demo", "--uninstall-repos"];
    let (code, failure) = lab.run(&command, &[]);
    assert_eq!(code, 1);
    assert_eq!(failure["error"], "uninstall");
    assert!(lab.root.join("bin/aigit-demo").is_file());
    fs::write(lab.repo.join("allow"), "").unwrap();
    lab.ok(&command);
    assert!(lab.repo.join("stopped").exists());
    assert!(!lab.root.join("bin/aigit-demo").exists());
}
