#![cfg(unix)]

use aigit_plugin_kit::platform;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn agent_dsh_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-agent-dsh")
}
const FAKE_DSH: &str = r##"#!/bin/sh
set -eu
mkdir -p "$DSH_HOME"
printf '%s\n' "$3 $4" >> "$DSH_HOME/calls"
if test "$1" != plugin || test "$2" != --profile; then exit 98; fi
profile="$3"
action="$4"
manifest="$DSH_HOME/profiles/$profile/package.json"
module="$DSH_HOME/profiles/$profile/node_modules/aigit-agent"
case "$action" in
    add)
        if test -e "$DSH_HOME/fail-add" || test -e "$DSH_HOME/fail-$profile-add"; then
            printf 'fake credential-free dsh failure\n' >&2
            exit 17
        fi
        test -f "$5/package.json"
        mkdir -p "$(dirname "$module")"
        ln -s "$5" "$module"
        if test -e "$DSH_HOME/interrupted-$profile"; then
            printf '{"dependencies":{"aigit-agent":"link:%s"}}\n' "$5" > "$manifest"
            exit 18
        fi
        printf '{"dependencies":{"aigit-agent":"link:%s"},"dsh":{"profile":{"bundles":["aigit-agent"]}}}\n' "$5" > "$manifest"
        ;;
    remove)
        test "$5" = aigit-agent
        if test -e "$DSH_HOME/fail-$profile-remove"; then exit 19; fi
        if test -L "$module"; then unlink "$module"; fi
        if test -e "$DSH_HOME/keep-dependency"; then exit 0; fi
        printf '{"dependencies":{}}\n' > "$manifest"
        ;;
    *) exit 99 ;;
esac
"##;

struct Sandbox {
    root: TempDir,
    repo: PathBuf,
    home: PathBuf,
    package: PathBuf,
    program: PathBuf,
    path: std::ffi::OsString,
}

impl Sandbox {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        let home = root.path().join("dsh-home");
        let bin = root.path().join("user tools");
        fs::create_dir_all(&bin).unwrap();
        let program = bin.join("aigit-agent-dsh");
        symlink(agent_dsh_bin(), &program).unwrap();
        let fake = bin.join("dsh");
        fs::write(&fake, FAKE_DSH).unwrap();
        platform::set_executable(&fake).unwrap();
        let package = root.path().join("bundle with spaces");
        copy_package(&package);
        let path =
            std::env::join_paths([bin, PathBuf::from("/usr/bin"), PathBuf::from("/bin")]).unwrap();
        let sandbox = Self {
            root,
            repo,
            home,
            package,
            program,
            path,
        };
        sandbox.git(&["init", "-q", "repo"]);
        sandbox.git(&["-C", "repo", "config", "user.name", "tester"]);
        sandbox.git(&["-C", "repo", "config", "user.email", "t@example.com"]);
        sandbox
    }

    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", &self.path)
            .env("HOME", self.root.path())
            .env("DSH_HOME", &self.home)
            .env("AIGIT_AGENT_DSH_PACKAGE", &self.package)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.root.path().join("gitconfig"))
            .current_dir(&self.repo);
        command
    }

    fn git(&self, args: &[&str]) {
        let output = self
            .command(platform::git_program())
            .current_dir(self.root.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    fn request(&self, op: &str) -> Value {
        self.request_with_dirs(op, json!([self.repo]))
    }

    fn request_with_dirs(&self, op: &str, dirs: Value) -> Value {
        json!({
            "version": 1,
            "id": "dsh",
            "op": op,
            "scope": "global",
            "dirs": dirs,
            "program": self.program,
        })
    }

    fn send(&self, op: &str, ok: bool) -> Value {
        let mut command = self.command(&self.program);
        self.send_request(&mut command, self.request(op), ok)
    }

    fn send_request(&self, command: &mut Command, request: Value, ok: bool) -> Value {
        let mut child = command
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
            .write_all(format!("{request}\n").as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.success(), ok, "{output:?}");
        assert_eq!(
            output.stdout.iter().filter(|byte| **byte == b'\n').count(),
            1
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["id"], "dsh");
        assert_eq!(value["ok"], ok);
        if ok {
            assert_eq!(value["scopes"], json!(["global"]));
            assert_eq!(value["wake"], json!({"can_wake":true,"checks_idle":true}));
        } else {
            assert_eq!(value["items"], json!([]));
            assert!(!value["message"].as_str().unwrap_or_default().is_empty());
        }
        value
    }

    fn manifest(&self, profile: &str) -> PathBuf {
        self.home
            .join("profiles")
            .join(profile)
            .join("package.json")
    }

    fn module(&self, profile: &str) -> PathBuf {
        self.manifest(profile)
            .with_file_name("node_modules")
            .join("aigit-agent")
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.home.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn copy_package(dst: &Path) {
    let src = aigit_test_kit::manifest_dir().join("../../hosts/dsh");
    fs::create_dir_all(dst.join("lib")).unwrap();
    for file in ["package.json", "cordis.patch.yml"] {
        fs::copy(src.join(file), dst.join(file)).unwrap();
    }
    for entry in fs::read_dir(src.join("lib")).unwrap() {
        let file = entry.unwrap();
        fs::copy(file.path(), dst.join("lib").join(file.file_name())).unwrap();
    }
}

#[test]
fn copied_dev_adapter_reads_the_bundle_next_to_its_own_target() {
    let mut sandbox = Sandbox::new();
    let workspace = sandbox.root.path().join("copy");
    let bundle = workspace.join("aigit-plus/aigit-agent/hosts/dsh");
    copy_package(&bundle);
    sandbox.program = workspace.join("target/debug/aigit-agent-dsh");
    fs::create_dir_all(sandbox.program.parent().unwrap()).unwrap();
    aigit_test_kit::copy_bin(agent_dsh_bin(), &sandbox.program);
    let plan = |ok| {
        let mut command = sandbox.command(&sandbox.program);
        command.env_remove("AIGIT_AGENT_DSH_PACKAGE");
        sandbox.send_request(&mut command, sandbox.request("plan"), ok);
    };
    plan(true);
    fs::write(bundle.join("lib/index.js"), "wrong version").unwrap();
    plan(false);
}

#[test]
fn setup_v1_runs_global_profile_lifecycle_and_reports_receipts() {
    let sandbox = Sandbox::new();
    let expected_affects = ["headless", "web"]
        .map(|profile| json!(sandbox.manifest(profile)))
        .to_vec();

    let plan = sandbox.send("plan", true);
    assert_eq!(plan["items"][0]["installed"], false);
    assert_eq!(plan["items"][0]["changed"], true);
    assert_eq!(plan["affects"], json!(expected_affects));
    assert!(sandbox.calls().is_empty());

    let check_empty = sandbox.send("check", true);
    assert_eq!(check_empty["items"][0]["installed"], false);
    assert_eq!(check_empty["items"][0]["changed"], false);

    let install = sandbox.send("install", true);
    assert_eq!(install["items"][0]["installed"], true);
    assert_eq!(install["items"][0]["changed"], true);
    assert_eq!(sandbox.calls(), ["headless add", "web add"]);
    let private_bundle = sandbox.home.join("aigit-agent-dsh/bundle");
    let patch = fs::read_to_string(private_bundle.join("cordis.patch.yml")).unwrap();
    assert!(
        patch.contains(&serde_json::to_string(&sandbox.program.display().to_string()).unwrap()),
        "{patch}"
    );
    for profile in ["headless", "web"] {
        assert_eq!(
            fs::read_link(sandbox.module(profile)).unwrap(),
            private_bundle
        );
    }

    let rerun = sandbox.send("install", true);
    assert_eq!(rerun["items"][0]["installed"], true);
    assert_eq!(rerun["items"][0]["changed"], false);
    assert_eq!(sandbox.calls().len(), 2);

    let check = sandbox.send("check", true);
    assert_eq!(check["items"][0]["installed"], true);
    let remove_plan = sandbox.send("remove_plan", true);
    assert_eq!(remove_plan["items"][0]["installed"], true);
    assert_eq!(remove_plan["items"][0]["changed"], true);
    assert_eq!(sandbox.calls().len(), 2);

    let remove = sandbox.send("remove", true);
    assert_eq!(remove["items"][0]["installed"], false);
    assert_eq!(remove["items"][0]["changed"], true);
    assert_eq!(sandbox.send("remove", true)["items"][0]["changed"], false);
    assert_eq!(
        sandbox.calls(),
        ["headless add", "web add", "headless remove", "web remove"]
    );
    for profile in ["headless", "web"] {
        let value: Value =
            serde_json::from_slice(&fs::read(sandbox.manifest(profile)).unwrap()).unwrap();
        assert_eq!(value["dependencies"].as_object().unwrap().len(), 0);
    }
}

#[test]
fn global_check_without_workdirs_rejects_an_uninstalled_dsh() {
    let sandbox = Sandbox::new();
    let mut command = sandbox.command(&sandbox.program);
    let result = sandbox.send_request(
        &mut command,
        sandbox.request_with_dirs("check", json!([])),
        false,
    );
    assert!(result["message"].as_str().unwrap().contains("尚未接入"));
    assert!(sandbox.calls().is_empty());
}

#[test]
fn same_name_foreign_source_is_preserved_by_check_install_and_remove() {
    let sandbox = Sandbox::new();
    let manifest = sandbox.manifest("headless");
    fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    let original = br#"{"dependencies":{"aigit-agent":"1.2.3"},"dsh":{"profile":{"bundles":["aigit-agent"]}}}"#;
    fs::write(&manifest, original).unwrap();

    for operation in ["check", "install", "remove"] {
        let result = sandbox.send(operation, false);
        assert!(result["message"].as_str().unwrap().contains("来源"));
        assert_eq!(fs::read(&manifest).unwrap(), original);
        assert!(sandbox.calls().is_empty());
    }
}

#[test]
fn private_bundle_conflicts_and_user_files_are_preserved() {
    let sandbox = Sandbox::new();
    let private_root = sandbox.home.join("aigit-agent-dsh");
    fs::create_dir_all(&private_root).unwrap();
    let user_file = private_root.join("notes.txt");
    fs::write(&user_file, "keep this file\n").unwrap();

    let result = sandbox.send("install", false);
    assert!(
        result["message"]
            .as_str()
            .unwrap()
            .contains("来源或适配器路径不符")
    );
    assert_eq!(fs::read_to_string(&user_file).unwrap(), "keep this file\n");
    assert!(sandbox.calls().is_empty());

    fs::remove_dir_all(&private_root).unwrap();
    assert_eq!(sandbox.send("install", true)["ok"], true);
    let bundle = private_root.join("bundle");
    let unmanaged = bundle.join("user-notes.txt");
    fs::write(&unmanaged, "retain on retry\n").unwrap();
    let result = sandbox.send("install", false);
    assert!(
        result["message"]
            .as_str()
            .unwrap()
            .contains("额外、缺失或改动")
    );
    assert_eq!(fs::read_to_string(unmanaged).unwrap(), "retain on retry\n");
    assert_eq!(sandbox.calls(), ["headless add", "web add"]);
}

#[test]
fn setup_v1_returns_failure_receipt_when_native_cli_fails() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(&sandbox.home).unwrap();
    fs::write(sandbox.home.join("fail-add"), "fail\n").unwrap();

    let failure = sandbox.send("install", false);
    assert!(
        failure["message"]
            .as_str()
            .unwrap()
            .contains("fake credential-free dsh failure")
    );
    assert!(!sandbox.manifest("headless").exists());
    assert_eq!(sandbox.calls(), ["headless add"]);
}

#[test]
fn setup_uses_configured_profiles_and_rejects_invalid_names() {
    let sandbox = Sandbox::new();
    sandbox.git(&[
        "-C",
        "repo",
        "config",
        "--local",
        "--add",
        "aigit-setup.dshProfiles",
        "sdk,acp",
    ]);
    let plan = sandbox.send("plan", true);
    assert_eq!(
        plan["affects"],
        json!([sandbox.manifest("acp"), sandbox.manifest("sdk")])
    );
    assert!(sandbox.calls().is_empty());

    sandbox.git(&[
        "-C",
        "repo",
        "config",
        "--local",
        "--unset-all",
        "aigit-setup.dshProfiles",
    ]);
    sandbox.git(&[
        "-C",
        "repo",
        "config",
        "--local",
        "aigit-setup.dshProfiles",
        "../outside",
    ]);
    let rejected = sandbox.send("plan", false);
    assert!(
        rejected["message"]
            .as_str()
            .unwrap()
            .contains("profile 名称无效")
    );
    assert!(sandbox.calls().is_empty());
}

#[test]
fn readonly_preview_never_creates_dsh_home_and_program_upgrade_self_updates() {
    let sandbox = Sandbox::new();
    assert!(!sandbox.home.exists());
    for op in ["plan", "check", "remove_plan"] {
        let res = sandbox.send(op, true);
        assert_eq!(res["items"][0]["installed"], false, "{op}: {res}");
        assert!(
            !sandbox.home.exists(),
            "{op} must stay strictly read-only and not create DSH_HOME"
        );
    }

    assert_eq!(sandbox.send("install", true)["items"][0]["installed"], true);

    // Switching adapter binary path must self-upgrade cleanly and allow removal.
    let v2 = sandbox.program.with_file_name("aigit-agent-dsh-v2");
    std::os::unix::fs::symlink(agent_dsh_bin(), &v2).unwrap();
    let mut moved = sandbox;
    moved.program = v2.clone();
    let chk = moved.send("check", true);
    assert_eq!(chk["items"][0]["installed"], false, "{chk}");
    let up = moved.send("install", true);
    assert_eq!(up["items"][0]["installed"], true, "{up}");
    assert_eq!(up["items"][0]["changed"], true, "{up}");
    let patch =
        fs::read_to_string(moved.home.join("aigit-agent-dsh/bundle/cordis.patch.yml")).unwrap();
    assert!(
        patch.contains(&serde_json::to_string(&v2.display().to_string()).unwrap()),
        "{patch}"
    );
    let rm = moved.send("remove", true);
    assert_eq!(rm["items"][0]["installed"], false, "{rm}");
    assert_eq!(rm["items"][0]["changed"], true, "{rm}");
}
