//! Exercise the standalone setup protocol with a private repository and Codex home.
#![cfg(unix)]

use aigit_plugin_kit::platform;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

#[path = "setup/concurrent.rs"]
mod concurrent;
#[path = "setup/recovery.rs"]
mod recovery;

fn agent_codex_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-agent-codex")
}
const SOURCE: &str = "aigit-marketplace";
const CACHE: &str = "plugins/cache/aigit/aigit-agent/0.1.0";
const USER_CONFIG: &str = "# keep this comment\nmodel = 'example'\n";
const FAKE: &str = r#"#!/bin/sh
set -eu
cd "$CODEX_HOME"
market=aigit-marketplace
cache=plugins/cache/aigit/aigit-agent
if test "$1" = app-server; then
    read -r init
    echo '{"id":1,"result":{}}'
    read -r initialized
    read -r request
    cat "$(dirname "$0")/../hooks-list.json"
    exit 0
fi
printf '%s\n' "$*" >> "$HOME/calls"
pause_if_requested() {
    if test -e "$HOME/pause-$1"; then
        touch "$HOME/paused"
        tries=0
        while test -e "$HOME/pause-$1"; do
            tries=$((tries + 1))
            if test "$tries" -gt 500; then exit 98; fi
            sleep 0.01
        done
    fi
}
case "$*" in
    "plugin marketplace add $CODEX_HOME/$market")
        printf '[marketplaces.aigit]\nsource_type="local"\nsource="%s"\n' "$4" >> config.toml ;;
    'plugin add aigit-agent@aigit --json')
        if test -e "$HOME/interrupt"; then exit 7; fi
        if test -e "$HOME/skip"; then exit 0; fi
        mkdir -p "$cache"
        pause_if_requested add
        cp -R "$market" "$cache/0.1.0"
        printf '[plugins."aigit-agent@aigit"]\nenabled=true\n' >> config.toml ;;
    'plugin remove aigit-agent@aigit --json')
        pause_if_requested remove
        sed '/^\[plugins\./,$d' config.toml > revised
        mv revised config.toml
        if test -d "$cache"; then mv "$cache" "$HOME/removed"; fi ;;
    'plugin marketplace remove aigit')
        if test -e "$HOME/interrupt"; then exit 8; fi
        sed '/^\[marketplaces\./,$d' config.toml > revised
        mv revised config.toml ;;
    *) exit 99 ;;
esac
"#;

struct Sandbox {
    root: TempDir,
    repo: PathBuf,
    home: PathBuf,
    program: PathBuf,
    path: std::ffi::OsString,
}

impl Sandbox {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        let home = root.path().join("codex home");
        let bin = root.path().join("user's tools");
        fs::create_dir(&bin).unwrap();
        let program = bin.join("aigit-agent-codex");
        symlink(agent_codex_bin(), &program).unwrap();
        fs::write(bin.join("codex"), FAKE).unwrap();
        platform::set_executable(&bin.join("codex")).unwrap();
        let path =
            std::env::join_paths([bin, PathBuf::from("/usr/bin"), PathBuf::from("/bin")]).unwrap();
        let lab = Self {
            root,
            repo,
            home,
            program,
            path,
        };
        lab.list_hooks("trusted");
        lab.git(&["init", "-q", "repo"]);
        lab.git(&[
            "-C",
            "repo",
            "config",
            "--local",
            "aigit-agent.host.codex.path",
            lab.program.to_str().unwrap(),
        ]);
        lab
    }

    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("PATH", &self.path)
            .env("HOME", self.root.path())
            .env("CODEX_HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&self.repo);
        cmd
    }

    fn list_hooks(&self, trust: &str) {
        let quoted = self.program.to_str().unwrap().replace('\'', "'\\''");
        let template: Value =
            serde_json::from_str(include_str!("../../../hosts/codex/hooks/hooks.json")).unwrap();
        let hooks: Vec<_> = template["hooks"]
            .as_object()
            .unwrap()
            .keys()
            .map(|event| {
                json!({"pluginId":"aigit-agent@aigit", "source":"plugin", "enabled":true,
                "command":format!("'{quoted}' hook {event}"), "trustStatus":trust})
            })
            .collect();
        let response = json!({"id":2,"result":{"data":[{"errors":[],"hooks":hooks}]}});
        fs::write(
            self.root.path().join("hooks-list.json"),
            response.to_string(),
        )
        .unwrap();
    }

    fn git(&self, args: &[&str]) {
        let out = self
            .command(platform::git_program())
            .current_dir(self.root.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }

    fn request(&self, op: &str) -> Value {
        json!({"version":1, "id":"codex", "scope":"global", "dirs":[self.repo],
            "program":self.program, "op":op})
    }

    fn start(&self, text: &str) -> std::process::Child {
        let mut child = self
            .command(&self.program)
            .arg("setup")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        child
    }

    fn send(&self, text: &str, ok: bool) -> Value {
        let out = self.start(text).wait_with_output().unwrap();
        assert_eq!(out.status.success(), ok, "{out:?}");
        assert_eq!(
            out.stdout.iter().filter(|b| **b == b'\n').count(),
            1,
            "{out:?}"
        );
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(value["ok"], ok, "{value}");
        assert_eq!(value["id"], "codex");
        assert_eq!(value["version"], 1);
        if ok {
            assert_eq!(value["scopes"], json!(["global"]));
            assert_eq!(value["wake"], json!({"can_wake":true,"checks_idle":true}));
        } else {
            assert_eq!(value["items"], json!([]));
            assert!(!value["message"].as_str().unwrap().is_empty());
        }
        value
    }

    fn call(&self, op: &str, installed: bool, changed: bool) -> Value {
        let value = self.send(&format!("{}\n", self.request(op)), true);
        let item = &value["items"][0];
        assert_eq!(item["dir"], json!(self.repo));
        assert_eq!(item["installed"], installed, "{value}");
        assert_eq!(item["changed"], changed, "{value}");
        value
    }

    fn reject(&self, op: &str) {
        self.send(&format!("{}\n", self.request(op)), false);
    }

    fn calls(&self) -> usize {
        fs::read_to_string(self.root.path().join("calls"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    fn verify_hooks(&self) {
        let quoted = self.program.to_str().unwrap().replace('\'', "'\\''");
        for base in [SOURCE, CACHE] {
            let hooks = self.home.join(base).join("hooks/hooks.json");
            let body: Value = serde_json::from_slice(&fs::read(hooks).unwrap()).unwrap();
            let hooks = body["hooks"].as_object().unwrap();
            assert_eq!(hooks.len(), 8);
            for event in [
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "SubagentStop",
                "Stop",
                "Interrupt",
                "SessionEnd",
            ] {
                let rules = &hooks[event];
                assert_eq!(rules.as_array().unwrap().len(), 1);
                let commands = rules[0]["hooks"].as_array().unwrap();
                assert_eq!(commands.len(), 1);
                assert_eq!(commands[0]["command"], format!("'{quoted}' hook {event}"));
                if matches!(event, "Stop" | "SubagentStop") {
                    assert_eq!(commands[0]["timeout"], 630);
                }
            }
        }
    }
}

#[test]
fn preview_check_and_invalid_requests_leave_a_fresh_home_absent() {
    let lab = Sandbox::new();
    let plan = lab.call("plan", false, true);
    assert_eq!(plan["notices"], json!([]));
    assert!(!plan["message"].as_str().unwrap().contains("/hooks"));
    for path in ["config.toml", SOURCE, "plugins/cache/aigit/aigit-agent"] {
        assert!(
            plan["affects"]
                .as_array()
                .unwrap()
                .contains(&json!(lab.home.join(path)))
        );
    }
    lab.call("check", false, false);
    lab.call("remove_plan", false, false);
    lab.call("remove", false, false);
    fs::create_dir(&lab.home).unwrap();
    lab.call("plan", false, true);
    lab.call("check", false, false);
    lab.call("remove_plan", false, false);
    lab.call("remove", false, false);
    assert_eq!(fs::read_dir(&lab.home).unwrap().count(), 0);
    fs::remove_dir(&lab.home).unwrap();
    let valid = lab.request("install");
    for (key, bad) in [
        ("scope", json!("project")),
        ("id", json!("other")),
        ("op", json!({"install":null})),
        ("version", json!(2)),
        ("program", json!(agent_codex_bin())),
        ("dirs", json!([lab.repo, lab.repo])),
        ("dirs", json!(["."])),
        ("dirs", json!([lab.root.path()])),
    ] {
        let mut req = valid.clone();
        req[key] = bad;
        lab.send(&format!("{req}\n"), false);
    }
    lab.send(&format!("{valid}\n{valid}\n"), false);
    lab.send(&valid.to_string(), false);
    assert!(!lab.home.exists());
    assert_eq!(lab.calls(), 0);
}

#[test]
fn global_install_is_idempotent_and_checks_every_command_in_both_copies() {
    let lab = Sandbox::new();
    fs::create_dir(&lab.home).unwrap();
    let config = lab.home.join("config.toml");
    fs::write(&config, USER_CONFIG).unwrap();
    let value = lab.call("install", true, true);
    assert!(value["message"].as_str().unwrap().contains("/hooks"));
    assert_eq!(value["notices"][0]["code"], "manual_trust");
    let prompt = value["notices"][0]["message"].as_str().unwrap();
    assert!(prompt.contains("/hooks"));
    lab.verify_hooks();
    let installed = fs::read(&config).unwrap();
    lab.call("plan", true, false);
    lab.call("install", true, false);
    lab.call("check", true, false);
    lab.call("remove_plan", true, true);
    assert_eq!(lab.calls(), 2);
    assert_eq!(fs::read(&config).unwrap(), installed);
    lab.call("remove", false, true);
    lab.call("remove", false, false);
    assert_eq!(lab.calls(), 4);
    assert!(!lab.home.join(SOURCE).exists());
    assert!(!lab.home.join(CACHE).exists());
    assert_eq!(fs::read_to_string(config).unwrap(), USER_CONFIG);
}

#[test]
fn check_reports_changed_approval_and_proves_the_upgraded_entry_runs() {
    let lab = Sandbox::new();
    lab.call("install", true, true);
    let before = fs::read(lab.home.join("config.toml")).unwrap();
    let hooks = lab.home.join(CACHE).join("hooks/hooks.json");
    let commands = fs::read(&hooks).unwrap();
    for trust in ["modified", "untrusted"] {
        lab.list_hooks(trust);
        let check = lab.call("check", true, false);
        assert_eq!(
            check["notices"][0]["code"], "hook_trust_required",
            "{check}"
        );
        assert!(check["message"].as_str().unwrap().contains(trust));
    }
    lab.list_hooks("trusted");
    let shell = lab.program.with_file_name("sh");
    fs::write(&shell, "#!/bin/sh\nexit 73\n").unwrap();
    platform::set_executable(&shell).unwrap();
    let broken = lab.call("check", true, false);
    assert_eq!(broken["notices"][0]["code"], "hook_check_failed");
    assert!(
        broken["message"].as_str().unwrap().contains("73"),
        "{broken}"
    );
    fs::remove_file(shell).unwrap();
    let next = lab.root.path().join("upgrade");
    fs::copy(agent_codex_bin(), &next).unwrap();
    fs::remove_file(&lab.program).unwrap();
    symlink(&next, &lab.program).unwrap();
    lab.call("install", true, false);
    assert_eq!(lab.call("check", true, false)["notices"], json!([]));
    assert_eq!(fs::read(hooks).unwrap(), commands);
    assert_eq!(fs::read(lab.home.join("config.toml")).unwrap(), before);
    assert_eq!(lab.calls(), 2);
}

#[test]
fn bare_repo_has_no_synthetic_items_and_missing_plugin_is_not_ready() {
    let mut lab = Sandbox::new();
    lab.git(&["init", "-q", "--bare", "bare.git"]);
    lab.repo = lab.root.path().join("bare.git");
    lab.git(&[
        "-C",
        "bare.git",
        "config",
        "--local",
        "aigit-agent.host.codex.path",
        lab.program.to_str().unwrap(),
    ]);
    for (op, ok, count) in [
        ("plan", true, 0),
        ("check", false, 0),
        ("remove_plan", true, 0),
        ("install", true, 2),
        ("check", true, 2),
        ("install", true, 2),
        ("remove_plan", true, 2),
        ("remove", true, 4),
        ("check", false, 4),
    ] {
        let mut req = lab.request(op);
        req["dirs"] = json!([]);
        let result = lab.send(&format!("{req}\n"), ok);
        assert_eq!(result["items"], json!([]));
        assert_eq!(lab.calls(), count);
    }
}

#[test]
fn protect_foreign_disabled_malformed_and_duplicate_entries_without_invoking_codex() {
    let lab = Sandbox::new();
    fs::create_dir(&lab.home).unwrap();
    for (file, text) in [
        (
            "config.toml",
            "[marketplaces.aigit]\nsource_type='local'\nsource='/other'",
        ),
        ("config.toml", "[plugins.'aigit-agent@other']\nenabled=true"),
        (
            "config.toml",
            "[plugins.'aigit-agent@aigit']\nenabled=false",
        ),
        ("config.toml", "[plugins.'aigit-agent@aigit']\nenabled=true"),
        ("config.toml", "[plugins.'other@aigit']\nenabled=true"),
        ("config.toml", "[marketplaces.aigit"),
        (
            "config.toml",
            "[[hooks.Stop]]\nhooks=[{command='aigit-agent hook codex Stop'}]",
        ),
        (
            "hooks.json",
            r#"{"hooks":{"Stop":[{"hooks":[{"command":"'/old/aigit-agent-codex' hook Stop"}]}]}}"#,
        ),
    ] {
        let path = lab.home.join(file);
        fs::write(&path, text).unwrap();
        for op in ["plan", "check", "remove_plan", "install", "remove"] {
            lab.reject(op);
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        fs::remove_file(path).unwrap();
    }
    assert_eq!(lab.calls(), 0);
    assert_eq!(fs::read_dir(&lab.home).unwrap().count(), 0);
}

#[test]
fn altered_or_linked_files_and_cached_old_hooks_block_install_and_removal() {
    let lab = Sandbox::new();
    lab.call("install", true, true);
    let config = lab.home.join("config.toml");
    let before = fs::read(&config).unwrap();
    for dir in [SOURCE, CACHE] {
        let file = lab.home.join(dir).join("hooks/hooks.json");
        let original = fs::read(&file).unwrap();
        let mut body: Value = serde_json::from_slice(&original).unwrap();
        body["hooks"]["SessionEnd"][0]["hooks"][0]["command"] =
            json!("aigit-agent hook codex SessionEnd");
        fs::write(&file, body.to_string()).unwrap();
        for op in ["check", "install", "remove"] {
            lab.reject(op);
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), body.to_string());
        fs::remove_file(&file).unwrap();
        let external = lab.root.path().join("private");
        fs::write(&external, &original).unwrap();
        symlink(&external, &file).unwrap();
        lab.reject("remove");
        assert_eq!(fs::read(&external).unwrap(), original);
        fs::remove_file(&file).unwrap();
        fs::write(&file, original).unwrap();
    }
    let extra = lab.home.join(CACHE).join("private");
    fs::write(&extra, "own file").unwrap();
    lab.reject("remove");
    assert_eq!(fs::read_to_string(extra).unwrap(), "own file");
    assert_eq!(fs::read(config).unwrap(), before);
    assert_eq!(lab.calls(), 2);
}

#[test]
fn retry_after_each_native_step_and_verify_the_cli_effect() {
    let lab = Sandbox::new();
    let interrupt = lab.root.path().join("interrupt");
    let skip = lab.root.path().join("skip");
    fs::write(&interrupt, "").unwrap();
    lab.reject("install");
    assert_eq!(lab.calls(), 2);
    fs::remove_file(&interrupt).unwrap();
    fs::write(&skip, "").unwrap();
    lab.reject("install");
    fs::remove_file(&skip).unwrap();
    lab.call("install", true, true);
    assert_eq!(lab.calls(), 4);
    fs::write(&interrupt, "").unwrap();
    lab.reject("remove");
    fs::remove_file(&interrupt).unwrap();
    lab.call("remove_plan", false, true);
    lab.call("remove", false, true);
    assert_eq!(lab.calls(), 7);
}

#[test]
fn two_worktrees_share_one_install_and_the_original_registration() {
    let lab = Sandbox::new();
    lab.git(&[
        "-C",
        "repo",
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@localhost",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "base",
    ]);
    lab.git(&[
        "-C",
        "repo",
        "worktree",
        "add",
        "-q",
        "--detach",
        "../linked",
    ]);
    let mut req = lab.request("install");
    req["dirs"] = json!([lab.root.path().join("linked"), lab.repo]);
    let result = lab.send(&format!("{req}\n"), true);
    let items = result["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for (index, item) in items.iter().enumerate() {
        assert_eq!(item["dir"], req["dirs"][index]);
        assert_eq!(item["installed"], true);
        assert_eq!(item["changed"], true);
    }
    let mut moved = lab;
    moved.program = PathBuf::from(agent_codex_bin());
    // Moved binary path marks the managed marketplace/cache outdated and self-upgrades in place.
    moved.call("check", false, false);
    moved.call("plan", false, true);
    assert_eq!(moved.calls(), 2);
    moved.call("install", true, true);
    assert_eq!(moved.calls(), 4);
    assert!(
        fs::read_to_string(moved.home.join(SOURCE).join("hooks/hooks.json"))
            .unwrap()
            .contains(agent_codex_bin())
    );
    moved.call("check", true, false);
    moved.call("remove", false, true);
    assert!(!moved.home.join(SOURCE).exists());
}

#[test]
fn extra_toml_metadata_keys_are_tolerated_while_foreign_source_stays_blocked() {
    let lab = Sandbox::new();
    lab.call("install", true, true);
    let config_path = lab.home.join("config.toml");
    let raw = fs::read_to_string(&config_path).unwrap();
    let updated = raw
        .replace(
            "source_type=\"local\"\n",
            "source_type=\"local\"\nupdated_at=\"2026-12-14\"\n",
        )
        .replace(
            "enabled=true\n",
            "enabled=true\ninstalled_at=\"2026-12-14\"\n",
        );
    assert!(
        updated.contains("updated_at") && updated.contains("installed_at"),
        "{raw}"
    );
    fs::write(&config_path, updated).unwrap();

    lab.call("check", true, false);
    lab.call("install", true, false);
    lab.call("remove", false, true);
}

#[test]
fn feature_opt_out_blocks_installation_before_any_native_step() {
    for feature in ["plugins", "hooks"] {
        let lab = Sandbox::new();
        fs::create_dir(&lab.home).unwrap();
        let path = lab.home.join("config.toml");
        let config = format!("[features]\n{feature} = false\n");
        fs::write(&path, &config).unwrap();
        for op in ["plan", "check", "install"] {
            lab.reject(op);
        }
        assert_eq!(lab.calls(), 0);
        assert_eq!(fs::read_to_string(&path).unwrap(), config);
        assert!(!lab.home.join(SOURCE).exists());
    }
}
