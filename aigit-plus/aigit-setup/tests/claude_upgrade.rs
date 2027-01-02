//! Claude 项目配置的接管、中断重跑与随包路径切换。原生 CLI 由隔离脚本模拟。
#![cfg(unix)]

use crate::common::upgrade::UpgradeEnv;
use crate::common::{Env, is_ignored, manifest_path, step};
use aigit_test_kit::write_exec;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

const CLAUDE: &str = include_str!("common/claude.py");
const SETTINGS: &str = ".claude/settings.json";
const MARKETS: &str = ".claude/plugins/known_marketplaces.json";
const MIXED: &str = r#"{"enabledPlugins":{"aigit-agent@aigit":true,"other@mkt":true},"permissions":{"allow":["Read"]}}"#;

fn actions(bin: &Path) -> Vec<Value> {
    fs::read_to_string(bin.join("claude.log"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn claude(report: &Value) -> &Value {
    report["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "claude")
        .unwrap()
}

fn market_at(path: &Path) -> String {
    json!({"aigit": {"source": {"source":"directory", "path":path}}}).to_string()
}

const KEY: &str = "aigit-agent.host.claude.path";
const ADAPTER: &str = "aigit-agent-hook";
const LOCAL: &str = ".claude/settings.local.json";
const DISABLED: &str = r#"{"enabledPlugins":{"aigit-agent@aigit":false},"keep":1}"#;

fn fixture(name: &str) -> Env {
    let env = Env::new(name);
    env.write_bin("claude", CLAUDE);
    env.repo.init_aigit();
    env
}

fn register(env: &Env) {
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            KEY,
            env.repo.bin_dir.join(ADAPTER).to_str().unwrap(),
        ],
    );
}

fn assert_blocked(env: &Env, args: &[&str]) {
    let result = env.setup(args);
    assert_eq!(result.code, 1, "{} {}", result.out, result.err);
    assert_eq!(result.json["failed_step"], "extra-hosts", "{}", result.out);
    assert_eq!(result.json["error"], "extra_host_failed", "{}", result.out);
}

#[test]
fn foreign_market_is_neither_claimed_installed_nor_removed() {
    let env = fixture("claude-foreign-market");
    let other = market_at(&env.repo.root.join("different/hosts/claude"));
    for value in ["{", other.as_str()] {
        env.repo.write(&env.repo.root, MARKETS, value);
        assert_blocked(&env, &["--host", "claude", "--dry-run"]);
        assert_blocked(&env, &["--only", "agent"]);
        assert_blocked(&env, &["--only", "agent", "--global"]);
        assert_eq!(env.repo.read(&env.repo.root, MARKETS), value);
        assert_eq!(
            env.repo
                .git_try(&env.repo.repo, &["config", "--local", "--get", KEY])
                .code,
            1
        );
    }
    register(&env);
    for dir in [&env.repo.root, &env.repo.repo] {
        env.repo.write(dir, SETTINGS, MIXED);
    }
    for args in [&["--check"][..], &["--check", "--global"][..]] {
        let report = env.setup(args);
        let host = claude(&report.json);
        assert_eq!(host["ok"], false, "{}", report.out);
        assert!(host["problem"].as_str().unwrap().contains("市场"));
    }
    assert_blocked(&env, &["--host", "claude", "--remove", "--global"]);
    assert!(actions(&env.repo.bin_dir).is_empty());
    for dir in [&env.repo.root, &env.repo.repo] {
        assert_eq!(env.repo.read(dir, SETTINGS), MIXED);
    }
    assert_eq!(env.repo.read(&env.repo.root, MARKETS), other);
}

#[test]
fn project_market_and_user_hooks_cannot_authorize_removal() {
    let env = fixture("claude-project-market");
    register(&env);
    for data in [
        json!({"extraKnownMarketplaces":{"aigit":{"source":{"source":"github","repo":"other/aigit"}}}}),
        json!({"hooks":{"Stop":[{"hooks":[{"command":"aigit-agent hook claude Stop"}]}]}}),
        json!({"enabledPlugins":{"aigit-agent@aigit":true}}),
    ] {
        let saved = data.to_string();
        env.repo.write(&env.repo.repo, SETTINGS, &saved);
        assert_blocked(&env, &["--host", "claude"]);
        assert_blocked(&env, &["--host", "claude", "--remove"]);
        assert_eq!(env.repo.read(&env.repo.repo, SETTINGS), saved);
    }
    assert!(actions(&env.repo.bin_dir).is_empty());
}

#[test]
fn disabled_project_is_not_reenabled_or_hidden_by_user_scope() {
    let env = fixture("claude-disable-project");
    assert_eq!(env.setup(&["--only", "agent", "--global"]).code, 0);
    env.repo.write(&env.repo.repo, SETTINGS, DISABLED);
    assert_blocked(&env, &["--only", "agent"]);
    let check = env.setup(&["--check"]);
    assert_eq!(claude(&check.json)["missing_dirs"], json!([env.repo.repo]));
    assert_eq!(
        claude(&env.setup(&["--check", "--global"]).json)["ok"],
        true
    );
    assert_eq!(env.repo.read(&env.repo.repo, SETTINGS), DISABLED);
    assert_eq!(actions(&env.repo.bin_dir).len(), 1);
}

#[test]
fn local_enable_without_registration_cannot_override_team_opt_out() {
    let env = fixture("claude-team-opt-out");
    env.repo.write(&env.repo.repo, SETTINGS, DISABLED);
    env.repo.write(&env.repo.repo, LOCAL, MIXED);
    assert_blocked(&env, &["--only", "agent", "--dry-run"]);
    assert_blocked(&env, &["--only", "agent"]);
    assert_eq!(env.repo.read(&env.repo.repo, SETTINGS), DISABLED);
    assert_eq!(env.repo.read(&env.repo.repo, LOCAL), MIXED);
    assert_eq!(claude(&env.setup(&["--check"]).json)["ok"], false);
    assert!(actions(&env.repo.bin_dir).is_empty());
}

#[test]
fn local_opt_out_does_not_leave_the_managed_project_hook_on_remove() {
    let env = fixture("claude-remove-under-local");
    for args in [&["--remove"][..], &["--remove", "--global"]] {
        assert_eq!(env.setup(&["--only", "agent"]).code, 0);
        assert!(manifest_path(&env, &env.repo.repo).exists());
        env.repo.write(&env.repo.repo, LOCAL, DISABLED);
        assert_eq!(claude(&env.setup(&["--check"]).json)["ok"], false);
        let out = env.setup(args);
        assert_eq!(out.code, 0, "{}", out.out);
        assert!(!env.repo.repo.join(SETTINGS).exists(), "{}", out.out);
        assert!(!manifest_path(&env, &env.repo.repo).exists());
        assert_eq!(env.repo.read(&env.repo.repo, LOCAL), DISABLED);
        fs::remove_file(env.repo.repo.join(LOCAL)).unwrap();
    }
}

#[test]
fn local_opt_out_stays_in_its_worktree_when_the_list_depends_on_cwd() {
    let env = fixture("claude-local-opt-out");
    let other = env.repo.connect("other");
    assert_eq!(env.setup(&["--only", "agent", "--global"]).code, 0);
    env.repo.write(&env.repo.repo, LOCAL, DISABLED);
    env.write_bin(
        "claude",
        &CLAUDE.replace(
            "scope=\"user\", enabled=True",
            "scope=\"user\", enabled=not Path('.claude/settings.local.json').exists()",
        ),
    );
    let check = env.setup(&["--check"]);
    assert_eq!(claude(&check.json)["scope"], "partial");
    assert_eq!(claude(&check.json)["missing_dirs"], json!([env.repo.repo]));
    assert_eq!(
        claude(&env.setup(&["--check", "--global"]).json)["ok"],
        true
    );
    assert!(!other.join(SETTINGS).exists());
    assert_eq!(env.repo.read(&env.repo.repo, LOCAL), DISABLED);
    assert_eq!(actions(&env.repo.bin_dir).len(), 1);
}

#[test]
fn incomplete_list_cannot_authorize_user_removal_or_a_second_project_install() {
    let env = fixture("claude-list-scope");
    assert_eq!(env.setup(&["--host", "claude"]).code, 0);
    assert_eq!(env.setup(&["--host", "claude", "--remove"]).code, 0);
    let listing = r#"[{"id":"aigit-agent@aigit","enabled":true,"projectPath":"/another"},{"id":"aigit-agent@aigit","scope":"user"},{"id":"aigit-agent@aigit","scope":"local","enabled":true}]"#;
    env.write_bin(
        "claude",
        &CLAUDE.replace("print(json.dumps(result))", &format!("print('{listing}')")),
    );
    env.repo.write(&env.repo.repo, LOCAL, MIXED);
    let install = env.setup(&["--only", "agent"]);
    assert_eq!(install.code, 0, "{}", install.out);
    assert_eq!(
        step(&install.json, "extra-hosts")["extra_hosts"][0]["items"][0]["message"],
        "local"
    );
    assert_eq!(
        claude(&env.setup(&["--check", "--global"]).json)["ok"],
        false
    );
    env.repo.write(&env.repo.root, SETTINGS, MIXED);
    assert_eq!(env.setup(&["--remove", "--global"]).code, 0);
    assert_eq!(env.repo.read(&env.repo.root, SETTINGS), MIXED);
    assert_eq!(env.repo.read(&env.repo.repo, LOCAL), MIXED);
    assert!(!env.repo.repo.join(SETTINGS).exists());
    assert_eq!(actions(&env.repo.bin_dir).len(), 2);
}

#[test]
fn preenabled_project_survives_failed_removal_and_reinstall() {
    let env = Env::new("claude-preenabled-fail");
    let pkg = env.repo.root.join(".claude/aigit-marketplace");
    let fail = env.write_bin("claude", CLAUDE).with_extension("fail");
    env.repo.write(
        &env.repo.repo,
        SETTINGS,
        r#"{"enabledPlugins":{"other@mkt":true},"permissions":{"allow":["Read"]}}"#,
    );
    let assert_state = |enabled: bool| {
        let cfg: Value = serde_json::from_str(&env.repo.read(&env.repo.repo, SETTINGS)).unwrap();
        assert_eq!(cfg["enabledPlugins"]["other@mkt"], true);
        assert_eq!(cfg["permissions"]["allow"], json!(["Read"]));
        assert_eq!(cfg["enabledPlugins"]["aigit-agent@aigit"] == true, enabled);
        assert!(!manifest_path(&env, &env.repo.repo).exists());
        assert!(!is_ignored(&env, &env.repo.repo, SETTINGS));
        let chk = env.setup(&["--check"]);
        assert_eq!(chk.code == 0, enabled, "{}", chk.out);
        assert_eq!(claude(&chk.json)["installed"], enabled);
    };
    let install = ["--only", "agent"];
    let initial = env.setup(&install);
    assert_eq!(step(&initial.json, "extra-hosts")["status"], "done");
    assert_state(true);
    assert_eq!(actions(&env.repo.bin_dir).len(), 1);
    fs::remove_file(env.repo.bin_dir.join("claude.log")).unwrap();

    for (op, args, error) in [
        ("uninstall", &["--remove"][..], "extra_host_failed"),
        ("install", &install[..], "extra_host_failed"),
    ] {
        fs::write(&fail, op).unwrap();
        let failed = env.setup(args);
        assert_eq!(failed.code, 1, "{}", failed.out);
        assert_eq!(failed.json["failed_step"], "extra-hosts");
        assert_eq!(failed.json["error"], error);
        if op == "uninstall" {
            assert_eq!(step(&failed.json, "uninstall:agent")["status"], "not_run");
        }
        assert_state(op == "uninstall");
        fs::remove_file(&fail).unwrap();
        let retry = env.setup(args);
        assert_eq!(retry.code, 0, "{}", retry.out);
        assert_state(op == "install");
    }
    let idem = env.setup(&install);
    assert_eq!(idem.code, 0, "{}", idem.out);
    assert_eq!(idem.json["changed"], false);
    let calls = actions(&env.repo.bin_dir);
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0][1], "uninstall");
    assert_eq!(calls[0], calls[1]);
    assert_eq!(calls[2][4], json!(pkg));
    assert_eq!(calls[2], calls[3]);
    assert!(!env.repo.root.join(SETTINGS).exists());
}

#[test]
fn registration_and_twelve_installed_commands_follow_current_through_upgrade_and_rollback() {
    let env = UpgradeEnv::new("claude-market");
    let current = env.repo.root.join("current's bin");
    let bin = current.join("bin");
    let exe = aigit_test_kit::build_bin(&env.setup_bin, "aigit-agent", ADAPTER);
    for dir in [&env.v1_bin, &env.v2_bin] {
        aigit_test_kit::link_bin(dir, &exe, ADAPTER);
        write_exec(dir.join("claude"), CLAUDE);
    }
    symlink(env.v1_bin.parent().unwrap(), &current).unwrap();
    let run = |args: &[&str]| env.run_aigit(&bin, &env.repo.repo, args);
    let dry = run(&["setup", "--only", "agent", "--dry-run", "--json"]);
    assert_eq!(dry.code, 0, "{}", dry.out);
    assert_eq!(
        env.repo
            .git_try(&env.repo.repo, &["config", "--get", KEY])
            .code,
        1
    );
    let market = env.repo.root.join(".claude/aigit-marketplace");
    assert!(!market.exists());
    let first = run(&["setup", "--only", "agent", "--json"]);
    assert_eq!(first.code, 0, "{}", first.out);
    assert_eq!(actions(&bin)[0][4], json!(market));
    assert_eq!(
        env.repo.git(&env.repo.repo, &["config", "--get-all", KEY]),
        bin.join(ADAPTER).to_str().unwrap()
    );
    let config: Value =
        serde_json::from_slice(&fs::read(market.join("hooks/hooks.json")).unwrap()).unwrap();
    assert_eq!(config["hooks"].as_object().unwrap().len(), 12);
    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PostToolUseFailure",
        "PostToolBatch",
        "PermissionRequest",
        "SubagentStart",
        "SubagentStop",
        "Stop",
        "StopFailure",
        "SessionEnd",
    ] {
        let rules = &config["hooks"][event];
        assert_eq!(rules.as_array().unwrap().len(), 1);
        assert_eq!(rules[0]["hooks"].as_array().unwrap().len(), 1);
        let command = rules[0]["hooks"][0]["command"].as_str().unwrap();
        assert!(command.ends_with("aigit-agent-hook' claude"));
        let mut payload = json!({"session_id":"native", "cwd":env.repo.repo, "hook_event_name":event, "tool_name":"Bash", "tool_input":{"command":"true"},"tool_use_id":"tool", "background_tasks":[],"source":"startup"});
        if matches!(event, "SubagentStart" | "SubagentStop") {
            payload["agent_id"] = json!("worker-1");
        }
        let out = env.exec_with_path(
            Path::new("sh"),
            &bin,
            &env.repo.repo,
            &[
                "-c",
                &format!("printf '%s' \"$1\" | {command}"),
                "hook",
                &payload.to_string(),
            ],
        );
        assert_eq!(out.code, 0, "{event} {} {}", out.out, out.err);
        assert!(out.err.is_empty(), "{event} {}", out.err);
        if event == "SessionStart" {
            let sessions = run(&["agent", "sessions", "--json"]);
            assert!(sessions.out.contains("claude/native"), "{}", sessions.out);
        }
    }
    for dir in [&env.v2_bin, &env.v1_bin, &env.v2_bin] {
        fs::remove_file(&current).unwrap();
        symlink(dir.parent().unwrap(), &current).unwrap();
        let rerun = run(&["setup", "--host", "claude", "--json"]);
        assert_eq!(rerun.code, 0, "{}", rerun.out);
        assert_eq!(rerun.json["changed"], false);
        let check = run(&["setup", "--check", "--json"]);
        assert_eq!(claude(&check.json)["program"], json!(bin.join(ADAPTER)));
        assert_eq!(actions(&env.v1_bin).len(), 1);
        assert!(actions(&env.v2_bin).is_empty());
    }
}

#[test]
fn stale_cache_duplicate_entry_and_modified_market_block_mutation() {
    let env = fixture("claude-cache");
    assert_eq!(env.setup(&["--host", "claude"]).code, 0);
    let config = env.repo.root.join(".claude");
    let file = config.join("aigit-marketplace/hooks/hooks.json");
    let mut hooks: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let cache = config.join("plugins/cache/old");
    let index = ".claude/plugins/installed_plugins.json";
    env.repo.write(
        &env.repo.root,
        index,
        &json!({"plugins":{"aigit-agent@aigit":[{"scope":"project","installPath":cache}]}})
            .to_string(),
    );
    let old = json!({"type":"command","command":"aigit-agent-claude hook Stop"});
    hooks["hooks"]["Stop"][0]["hooks"]
        .as_array_mut()
        .unwrap()
        .push(old);
    env.repo
        .write(&cache, "hooks/hooks.json", &hooks.to_string());
    // Duplicate hook entries in cache still block install and fail --check,
    // while --remove must never be blocked by a stale/duplicate cache.
    assert_blocked(&env, &["--host", "claude"]);
    assert_eq!(env.setup(&["--host", "claude", "--check"]).code, 1);
    let removed = env.setup(&["--host", "claude", "--remove"]);
    assert_eq!(removed.code, 0, "{} {}", removed.out, removed.err);

    // Hand-edited marketplace hooks.json is STILL protected and never overwritten.
    fs::remove_file(env.repo.root.join(index)).unwrap();
    fs::write(&file, "user content").unwrap();
    assert_blocked(&env, &["--host", "claude"]);
    assert_eq!(fs::read_to_string(&file).unwrap(), "user content");
}

#[test]
fn moved_claude_adapter_self_upgrades_marketplace_and_removes_cleanly() {
    let env = fixture("claude-self-upgrade");
    assert_eq!(env.setup(&["--host", "claude"]).code, 0);
    let file = env
        .repo
        .root
        .join(".claude/aigit-marketplace/hooks/hooks.json");
    let before = fs::read_to_string(&file).unwrap();
    assert!(before.contains(ADAPTER));

    // Switch registered adapter path to a v2 symlink: managed marketplace self-upgrades in place.
    let v2 = env.repo.bin_dir.join("aigit-agent-claude-v2");
    symlink(env.repo.bin_dir.join(ADAPTER), &v2).unwrap();
    env.repo.git(
        &env.repo.repo,
        &["config", "--local", KEY, v2.to_str().unwrap()],
    );
    assert_eq!(env.setup(&["--host", "claude", "--check"]).code, 1);

    let upgraded = env.setup(&["--host", "claude"]);
    assert_eq!(upgraded.code, 0, "{} {}", upgraded.out, upgraded.err);
    assert_eq!(upgraded.json["changed"], true);
    let after = fs::read_to_string(&file).unwrap();
    assert!(after.contains("aigit-agent-claude-v2"), "{after}");
    assert_eq!(env.setup(&["--host", "claude", "--check"]).code, 0);

    // Removing with original v1 path (outdated marketplace) still succeeds cleanly.
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            KEY,
            env.repo.bin_dir.join(ADAPTER).to_str().unwrap(),
        ],
    );
    let rm = env.setup(&["--host", "claude", "--remove"]);
    assert_eq!(rm.code, 0, "{} {}", rm.out, rm.err);
}

#[test]
fn symlink_and_explicit_registration_are_never_replaced() {
    let env = fixture("claude-links");
    let outside = env.repo.root.join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, env.repo.repo.join(".claude")).unwrap();
    assert_blocked(&env, &["--host", "claude"]);
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    let chosen = env.repo.root.join("missing-adapter");
    env.repo
        .git(&env.repo.repo, &["config", KEY, chosen.to_str().unwrap()]);
    assert_blocked(&env, &["--host", "claude"]);
    assert_eq!(
        env.repo.git(&env.repo.repo, &["config", "--get-all", KEY]),
        chosen.to_str().unwrap()
    );
    assert!(actions(&env.repo.bin_dir).is_empty());
}

#[test]
fn check_tells_whether_claude_for_windows_has_reached_the_repository() {
    let env = fixture("claude-windows");
    assert_eq!(env.setup(&["--host", "claude", "--global"]).code, 0);
    let codes = || -> Vec<String> {
        let report = env.setup(&["--host", "claude", "--check", "--global"]);
        assert_eq!(report.code, 0, "{} {}", report.out, report.err);
        let notices = report.json["host_summary"]["notices"].as_array().unwrap();
        notices
            .iter()
            .map(|notice| notice["code"].as_str().unwrap().to_string())
            .collect()
    };
    let unseen: &[&str] = if aigit_plugin_kit::platform::is_wsl() {
        &["windows_claude_not_seen"]
    } else {
        &[]
    };
    assert_eq!(codes(), unseen);
    env.repo
        .write(&env.repo.repo, ".git/aigit/agent/windows-claude", "\n");
    assert_eq!(codes(), ["windows_claude_connected"]);
}
