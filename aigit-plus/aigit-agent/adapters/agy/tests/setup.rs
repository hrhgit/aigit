//! Standalone protocol tests for `aigit-agent-agy setup` (project & global).
#![cfg(unix)]

use aigit_plugin_kit::platform;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use tempfile::TempDir;

#[path = "setup/global.rs"]
mod global;

fn agent_agy_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-agent-agy")
}
const PROJECT_REL: &str = ".agents/plugins/aigit-agent";
const EVENTS: [&str; 5] = [
    "SessionStart",
    "PreInvocation",
    "PreToolUse",
    "PostToolUse",
    "Stop",
];

const FAKE_AGY: &str = r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$HOME/agy-calls.log"
dst="$HOME/.gemini/config/plugins/aigit-agent"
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
case "${1:-} ${2:-}" in
    "plugin list")
        if test -f "$HOME/agy-list.json"; then
            cat "$HOME/agy-list.json"
        elif test -f "$dst/plugin.json" && test -f "$dst/hooks.json"; then
            printf '[{"name":"aigit-agent","enabled":true}]\n'
        else
            printf '[]\n'
        fi
        ;;
    "plugin install")
        pause_if_requested install
        if test -e "$HOME/fail-install"; then exit 7; fi
        if test -e "$HOME/skip-install"; then exit 0; fi
        rm -rf "$dst"
        mkdir -p "$dst"
        cp -R "$3"/. "$dst"/
        ;;
    "plugin uninstall")
        pause_if_requested uninstall
        if test -e "$HOME/fail-uninstall"; then exit 8; fi
        rm -rf "$dst"
        rm -f "$HOME/agy-list.json"
        ;;
    *) exit 99 ;;
esac
"#;

pub(crate) struct Sandbox {
    pub(crate) root: TempDir,
    pub(crate) repo: PathBuf,
    pub(crate) bin: PathBuf,
    pub(crate) program: PathBuf,
    pub(crate) path: std::ffi::OsString,
}

impl Sandbox {
    pub(crate) fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        // Include space & apostrophe to test POSIX shell quoting in hooks.json.
        let bin = root.path().join("user's bin");
        fs::create_dir(&bin).unwrap();
        let program = bin.join("aigit-agent-agy");
        symlink(agent_agy_bin(), &program).unwrap();
        let fake = bin.join("agy");
        fs::write(&fake, FAKE_AGY).unwrap();
        platform::set_executable(&fake).unwrap();
        let hosts_dst = root.path().join("hosts").join("agy");
        copy_hosts_agy(&hosts_dst);
        let path = std::env::join_paths([
            bin.clone(),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ])
        .unwrap();
        let lab = Self {
            root,
            repo,
            bin,
            program,
            path,
        };
        lab.git(&["init", "-q", "-b", "main", "repo"]);
        lab.git(&["-C", "repo", "config", "user.name", "tester"]);
        lab.git(&["-C", "repo", "config", "user.email", "t@example.com"]);
        fs::write(lab.repo.join("README.md"), "seed\n").unwrap();
        lab.git(&["-C", "repo", "add", "."]);
        lab.git(&["-C", "repo", "commit", "-qm", "init"]);
        lab
    }

    pub(crate) fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("PATH", &self.path)
            .env("HOME", self.root.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(&self.repo);
        cmd
    }

    pub(crate) fn git(&self, args: &[&str]) {
        let out = self
            .command(platform::git_program())
            .current_dir(self.root.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }

    pub(crate) fn request(&self, op: &str, scope: &str, dirs: &[&Path]) -> Value {
        json!({
            "version": 1,
            "id": "agy",
            "op": op,
            "scope": scope,
            "dirs": dirs,
            "program": self.program,
        })
    }

    pub(crate) fn start(&self, text: &str) -> Child {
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

    pub(crate) fn send_with(&self, program: &Path, req: &Value, ok: bool) -> Value {
        let mut child = self
            .command(program)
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
            .write_all(format!("{req}\n").as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.success(), ok, "{out:?}");
        assert_eq!(
            out.stdout.iter().filter(|b| **b == b'\n').count(),
            1,
            "{out:?}"
        );
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(value["ok"], ok, "{value}");
        assert_eq!(value["id"], "agy");
        assert_eq!(value["version"], 1);
        if ok {
            assert_eq!(value["scopes"], json!(["project", "global"]));
            assert_eq!(
                value["wake"],
                json!({"can_wake": true, "checks_idle": false})
            );
        }
        value
    }

    pub(crate) fn send(&self, req: &Value, ok: bool) -> Value {
        self.send_with(&self.program, req, ok)
    }

    pub(crate) fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.root.path().join("agy-calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    pub(crate) fn project_dir(&self, wt: &Path) -> PathBuf {
        wt.join(PROJECT_REL)
    }

    pub(crate) fn global_dir(&self) -> PathBuf {
        self.root.path().join(".gemini/config/plugins/aigit-agent")
    }
}

fn copy_hosts_agy(dst: &Path) {
    let src = aigit_test_kit::manifest_dir().join("../../hosts/agy");
    fs::create_dir_all(dst.join("assets")).unwrap();
    for rel in ["plugin.json", "hooks.json", "README.md", "assets/logo.svg"] {
        fs::copy(src.join(rel), dst.join(rel)).unwrap();
    }
}

pub(crate) fn assert_rendered_hooks(hooks_path: &Path, program: &Path) {
    let doc: Value = serde_json::from_slice(&fs::read(hooks_path).unwrap()).unwrap();
    let group = doc["aigit"].as_object().unwrap();
    assert_eq!(group.len(), EVENTS.len(), "{doc}");
    let quoted = format!("'{}'", program.display().to_string().replace('\'', "'\\''"));
    for event in EVENTS {
        let entries = group[event].as_array().unwrap();
        assert_eq!(entries.len(), 1, "{event}: {doc}");
        let cmd_obj = entries[0]
            .get("hooks")
            .and_then(Value::as_array)
            .map(|h| {
                assert_eq!(h.len(), 1, "{event}: {doc}");
                &h[0]
            })
            .unwrap_or(&entries[0]);
        assert_eq!(cmd_obj["type"], "command", "{event}");
        assert_eq!(
            cmd_obj["command"],
            format!("{quoted} hook {event}"),
            "{event}: {doc}"
        );
    }
}

#[test]
fn project_lifecycle_quotes_program_and_stays_isolated_from_home() {
    let lab = Sandbox::new();
    let dir = lab.repo.as_path();

    let plan = lab.send(&lab.request("plan", "project", &[dir]), true);
    assert_eq!(plan["items"][0]["installed"], false);
    assert_eq!(plan["items"][0]["changed"], true);
    assert!(!lab.root.path().join(".gemini").exists());
    assert!(lab.calls().is_empty());

    let install = lab.send(&lab.request("install", "project", &[dir]), true);
    assert_eq!(install["items"][0]["installed"], true);
    assert_eq!(install["items"][0]["changed"], true);
    assert!(!lab.root.path().join(".gemini").exists());
    assert!(lab.calls().is_empty());
    assert_rendered_hooks(&lab.project_dir(dir).join("hooks.json"), &lab.program);

    let check = lab.send(&lab.request("check", "project", &[dir]), true);
    assert_eq!(check["items"][0]["installed"], true);
    assert_eq!(check["items"][0]["changed"], false);

    let rerun = lab.send(&lab.request("install", "project", &[dir]), true);
    assert_eq!(rerun["items"][0]["installed"], true);
    assert_eq!(rerun["items"][0]["changed"], false);

    let rm_plan = lab.send(&lab.request("remove_plan", "project", &[dir]), true);
    assert_eq!(rm_plan["items"][0]["installed"], true);
    assert_eq!(rm_plan["items"][0]["changed"], true);

    let removed = lab.send(&lab.request("remove", "project", &[dir]), true);
    assert_eq!(removed["items"][0]["installed"], false);
    assert_eq!(removed["items"][0]["changed"], true);
    assert!(!lab.project_dir(dir).exists());
    assert!(!lab.root.path().join(".gemini").exists());
    assert!(lab.calls().is_empty());
}

#[test]
fn project_refuses_legacy_unmanaged_duplicate_symlink_and_tracked_conflicts() {
    let lab = Sandbox::new();
    let dir = lab.repo.as_path();

    // 1. Duplicate standalone `.agents/hooks.json` mentioning aigit-agent is refused.
    fs::create_dir_all(dir.join(".agents")).unwrap();
    fs::write(
        dir.join(".agents/hooks.json"),
        r#"{"aigit":{"Stop":[{"type":"command","command":"aigit-agent hook agy Stop"}]}}"#,
    )
    .unwrap();
    let dup = lab.send(&lab.request("plan", "project", &[dir]), false);
    assert!(
        dup["message"].as_str().unwrap().contains("hooks.json"),
        "{dup}"
    );
    fs::remove_file(dir.join(".agents/hooks.json")).unwrap();

    // 2. Unmanaged legacy `.agents/plugins/aigit-agent/hooks.json` is preserved on remove,
    //    and safely backed up to `<data>/setup/backup/` before installing rendered hooks.
    let dst = lab.project_dir(dir);
    fs::create_dir_all(&dst).unwrap();
    let legacy = r#"{"aigit":{"Stop":[{"type":"command","command":"aigit-agent hook agy Stop"}]}}"#;
    fs::write(dst.join("hooks.json"), legacy).unwrap();

    let rm = lab.send(&lab.request("remove", "project", &[dir]), true);
    assert_eq!(rm["items"][0]["installed"], false);
    assert_eq!(rm["items"][0]["changed"], false);
    assert_eq!(fs::read_to_string(dst.join("hooks.json")).unwrap(), legacy);

    let upgraded = lab.send(&lab.request("install", "project", &[dir]), true);
    assert_eq!(upgraded["items"][0]["installed"], true, "{upgraded}");
    assert_eq!(upgraded["items"][0]["changed"], true, "{upgraded}");
    assert!(
        upgraded["message"].as_str().unwrap().contains("备份"),
        "{upgraded}"
    );
    assert_rendered_hooks(&dst.join("hooks.json"), &lab.program);
    assert!(dir.join(".git/aigit/setup/backup").is_dir());
    fs::remove_dir_all(&dst).unwrap();

    // 3. Symlinked plugin directory is refused without writing through it.
    let outside = lab.root.path().join("outside-plugin");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(dir.join(".agents/plugins")).unwrap();
    symlink(&outside, &dst).unwrap();
    let sym = lab.send(&lab.request("install", "project", &[dir]), false);
    assert!(sym["message"].as_str().unwrap().contains("软链接"), "{sym}");
    assert!(fs::read_dir(&outside).unwrap().next().is_none());
    fs::remove_file(&dst).unwrap();

    // 4. Git-tracked conflicting file is refused without overwriting.
    fs::create_dir_all(&dst).unwrap();
    fs::write(dst.join("README.md"), "user tracked readme\n").unwrap();
    lab.git(&[
        "-C",
        "repo",
        "add",
        "-f",
        ".agents/plugins/aigit-agent/README.md",
    ]);
    lab.git(&["-C", "repo", "commit", "-qm", "track readme"]);
    let tracked = lab.send(&lab.request("install", "project", &[dir]), false);
    assert!(
        tracked["message"]
            .as_str()
            .unwrap()
            .contains("已被 git 跟踪"),
        "{tracked}"
    );
    assert_eq!(
        fs::read_to_string(dst.join("README.md")).unwrap(),
        "user tracked readme\n"
    );
}

#[test]
fn project_upgrade_and_multi_worktree_preserve_extras_and_backup_tampered() {
    let lab = Sandbox::new();
    let wt2 = lab.root.path().join("wt2");
    lab.git(&[
        "-C",
        "repo",
        "worktree",
        "add",
        "-q",
        "-b",
        "wt2",
        wt2.to_str().unwrap(),
    ]);

    let install = lab.send(&lab.request("install", "project", &[&lab.repo, &wt2]), true);
    assert_eq!(install["items"][0]["changed"], true);
    assert_eq!(install["items"][1]["changed"], true);

    // Add extra user file in repo and tamper README.md in wt2.
    let extra = lab.project_dir(&lab.repo).join("user-note.md");
    fs::write(&extra, "keep me\n").unwrap();
    fs::write(lab.project_dir(&wt2).join("README.md"), "tampered\n").unwrap();

    // Check reports repo clean, wt2 drifted.
    let chk = lab.send(&lab.request("check", "project", &[&lab.repo, &wt2]), true);
    assert_eq!(chk["items"][0]["installed"], true, "{chk}");
    assert_eq!(chk["items"][1]["installed"], false, "{chk}");

    // Upgrade program path: repo updates owned files & keeps extra; wt2 backs up tampered README.
    let v2 = lab.bin.join("aigit-agent-agy-v2");
    symlink(agent_agy_bin(), &v2).unwrap();
    let mut up_req = lab.request("install", "project", &[&lab.repo, &wt2]);
    up_req["program"] = json!(v2);
    let up = lab.send_with(&v2, &up_req, true);
    assert_eq!(up["items"][0]["installed"], true, "{up}");
    assert_eq!(up["items"][1]["installed"], true, "{up}");
    assert_rendered_hooks(&lab.project_dir(&lab.repo).join("hooks.json"), &v2);
    assert_rendered_hooks(&lab.project_dir(&wt2).join("hooks.json"), &v2);
    assert_eq!(fs::read_to_string(&extra).unwrap(), "keep me\n");
    assert!(lab.repo.join(".git/aigit/setup/backup").is_dir());

    // Remove leaves extra user file untouched.
    let mut rm_req = lab.request("remove", "project", &[&lab.repo, &wt2]);
    rm_req["program"] = json!(v2);
    let rm = lab.send_with(&v2, &rm_req, true);
    assert_eq!(rm["items"][0]["installed"], false);
    assert_eq!(rm["items"][1]["installed"], false);
    assert_eq!(fs::read_to_string(&extra).unwrap(), "keep me\n");
    assert!(!lab.project_dir(&wt2).exists());
}

#[test]
fn protocol_rejects_bad_version_id_scope_frame_and_bare_repo() {
    let lab = Sandbox::new();
    let dir = lab.repo.as_path();

    let mut bad_ver = lab.request("plan", "project", &[dir]);
    bad_ver["version"] = json!(2);
    let out = lab
        .start(&format!("{bad_ver}\n"))
        .wait_with_output()
        .unwrap();
    assert!(!out.status.success());
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["ok"], false);
    assert!(val["message"].as_str().unwrap().contains("版本"), "{val}");

    let mut bad_id = lab.request("plan", "project", &[dir]);
    bad_id["id"] = json!("other");
    lab.send(&bad_id, false);

    let mut bad_scope = lab.request("plan", "project", &[dir]);
    bad_scope["scope"] = json!("workspace");
    lab.send(&bad_scope, false);

    // Trailing frame must be rejected cleanly.
    let req = lab.request("plan", "project", &[dir]);
    let out = lab
        .start(&format!("{req}\n{req}\n"))
        .wait_with_output()
        .unwrap();
    assert!(!out.status.success());

    // Empty dirs (bare repo) fails project plan/install without global install, succeeds remove.
    let bare_plan = lab.send(&lab.request("plan", "project", &[]), false);
    assert!(
        bare_plan["message"].as_str().unwrap().contains("裸仓库"),
        "{bare_plan}"
    );
    let bare_rm = lab.send(&lab.request("remove", "project", &[]), true);
    assert_eq!(bare_rm["items"], json!([]));
}

#[test]
fn global_self_upgrades_on_program_change_and_project_ignores_readme_diff() {
    let lab = Sandbox::new();
    let dir = lab.repo.as_path();

    let inst = lab.send(&lab.request("install", "global", &[dir]), true);
    assert_eq!(inst["items"][0]["installed"], true, "{inst}");

    // Changing global README.md / logo.svg must NOT break project-level probe/install.
    fs::write(lab.global_dir().join("README.md"), "older doc\n").unwrap();
    let proj_chk = lab.send(&lab.request("check", "project", &[dir]), true);
    assert_eq!(proj_chk["items"][0]["installed"], true, "{proj_chk}");
    let proj_inst = lab.send(&lab.request("install", "project", &[dir]), true);
    assert_eq!(proj_inst["items"][0]["installed"], true, "{proj_inst}");
    assert_eq!(proj_inst["items"][0]["changed"], false, "{proj_inst}");

    // Restore clean v1 install, then switch to v2 binary path: global must self-upgrade & remove.
    fs::remove_dir_all(lab.global_dir()).unwrap();
    assert_eq!(
        lab.send(&lab.request("install", "global", &[dir]), true)["items"][0]["installed"],
        true
    );
    let v2 = lab.bin.join("aigit-agent-agy-v2");
    symlink(agent_agy_bin(), &v2).unwrap();
    let mut chk_v2 = lab.request("check", "global", &[dir]);
    chk_v2["program"] = json!(v2);
    let chk = lab.send_with(&v2, &chk_v2, true);
    assert_eq!(chk["items"][0]["installed"], false, "{chk}");

    let mut up_v2 = lab.request("install", "global", &[dir]);
    up_v2["program"] = json!(v2);
    let up = lab.send_with(&v2, &up_v2, true);
    assert_eq!(up["items"][0]["installed"], true, "{up}");
    assert_eq!(up["items"][0]["changed"], true, "{up}");
    assert_rendered_hooks(&lab.global_dir().join("hooks.json"), &v2);

    // Removing with original v1 path also succeeds (never blocked by stale path).
    let rm = lab.send(&lab.request("remove", "global", &[dir]), true);
    assert_eq!(rm["items"][0]["installed"], false, "{rm}");
    assert_eq!(rm["items"][0]["changed"], true, "{rm}");
    assert!(!lab.global_dir().exists());
}
