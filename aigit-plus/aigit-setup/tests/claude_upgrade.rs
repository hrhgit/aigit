//! Claude 项目配置的接管、中断重跑与随包路径切换。原生 CLI 由隔离脚本模拟。
#![cfg(unix)]

mod common;

use aigit_plugin_kit::testing::write_exec;
use common::upgrade::UpgradeEnv;
use common::{Env, copy_tree, is_ignored, manifest_path, source_hosts_dir, step};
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

#[test]
fn foreign_market_is_neither_claimed_installed_nor_removed() {
    let env = Env::new("claude-foreign-market");
    let package = env.copy_host_package("claude");
    env.write_bin("claude", CLAUDE);
    env.repo.init_aigit();
    let other = market_at(&env.repo.root.join("different/hosts/claude"));
    env.repo.write(&env.repo.root, MARKETS, "{");
    let preview = env.setup(&["--only", "agent", "--dry-run"]);
    assert_eq!(step(&preview.json, "host:claude")["status"], "skip");
    assert_eq!(env.repo.read(&env.repo.root, MARKETS), "{");
    env.repo.write(&env.repo.root, MARKETS, &other);
    for args in [
        &["--only", "agent"][..],
        &["--only", "agent", "--global"][..],
    ] {
        let install = env.setup(args);
        assert_eq!(
            step(&install.json, "host:claude")["status"],
            "skip",
            "{}",
            install.out
        );
        assert!(actions(&env.repo.bin_dir).is_empty());
    }
    for dir in [&env.repo.root, &env.repo.repo] {
        env.repo.write(dir, SETTINGS, MIXED);
    }
    for args in [&["--check"][..], &["--check", "--global"][..]] {
        let report = env.setup(args);
        let host = claude(&report.json);
        assert_eq!(host["ok"], false, "{}", report.out);
        assert!(host["problem"].as_str().unwrap().contains("市场"));
    }
    let remove = env.setup(&["--remove", "--global"]);
    assert_eq!(remove.code, 0, "{}", remove.out);
    assert!(actions(&env.repo.bin_dir).is_empty());
    for dir in [&env.repo.root, &env.repo.repo] {
        assert_eq!(env.repo.read(dir, SETTINGS), MIXED);
    }
    assert_eq!(env.repo.read(&env.repo.root, MARKETS), other);
    env.repo
        .write(&env.repo.root, MARKETS, &market_at(&package));
    assert_eq!(claude(&env.setup(&["--check"]).json)["ok"], true);
}

#[test]
fn project_market_cannot_authorize_removing_an_unrelated_package() {
    let env = Env::new("claude-project-market");
    env.copy_host_package("claude");
    env.write_bin("claude", CLAUDE);
    env.repo.init_aigit();
    let mut cfg: Value = serde_json::from_str(MIXED).unwrap();
    cfg["extraKnownMarketplaces"] =
        json!({"aigit":{"source":{"source":"github","repo":"example/other"}}});
    let saved = cfg.to_string();
    env.repo.write(&env.repo.repo, SETTINGS, &saved);
    let install = env.setup(&["--only", "agent"]);
    assert_eq!(install.code, 0, "{}", install.out);
    assert_eq!(claude(&env.setup(&["--check"]).json)["ok"], false);
    assert_eq!(env.setup(&["--remove"]).code, 0);
    assert_eq!(env.repo.read(&env.repo.repo, SETTINGS), saved);
    assert!(actions(&env.repo.bin_dir).is_empty());
}

#[test]
fn disabled_project_is_not_reenabled_or_hidden_by_user_scope() {
    let env = Env::new("claude-disable-project");
    env.copy_host_package("claude");
    env.write_bin("claude", CLAUDE);
    env.repo.init_aigit();
    let disabled = r#"{"enabledPlugins":{"aigit-agent@aigit":false},"keep":1}"#;
    env.repo.write(&env.repo.repo, SETTINGS, disabled);
    env.repo.write(&env.repo.root, SETTINGS, MIXED);
    let install = env.setup(&["--only", "agent"]);
    assert_eq!(install.code, 0, "{}", install.out);
    assert_eq!(step(&install.json, "host:claude")["status"], "skip");
    let check = env.setup(&["--check"]);
    assert_eq!(check.code, 1, "{}", check.out);
    let h = claude(&check.json);
    assert_eq!(h["ok"], false);
    assert_eq!(h["active_scopes"], json!(["global"]));
    assert!(h["problem"].as_str().unwrap().contains("停用"));
    let global = env.setup(&["--check", "--global"]);
    assert_eq!(claude(&global.json)["ok"], true);
    fs::remove_file(env.repo.root.join(SETTINGS)).unwrap();
    let retry = env.setup(&["--only", "agent"]);
    assert_eq!(retry.code, 0, "{}", retry.out);
    assert_eq!(env.repo.read(&env.repo.repo, SETTINGS), disabled);
    assert!(actions(&env.repo.bin_dir).is_empty());
}

#[test]
fn local_enable_without_a_registration_does_not_override_team_opt_out() {
    let env = Env::new("claude-team-opt-out");
    env.copy_host_package("claude");
    env.write_bin("claude", CLAUDE);
    env.repo.init_aigit();
    let disabled = r#"{"enabledPlugins":{"aigit-agent@aigit":false},"keep":1}"#;
    let local = ".claude/settings.local.json";
    env.repo.write(&env.repo.repo, SETTINGS, disabled);
    env.repo.write(&env.repo.repo, local, MIXED);
    for args in [&["--only", "agent", "--dry-run"][..], &["--only", "agent"]] {
        let out = env.setup(args);
        assert_eq!(
            step(&out.json, "host:claude")["status"],
            "skip",
            "{}",
            out.out
        );
    }
    assert_eq!(env.repo.read(&env.repo.repo, SETTINGS), disabled);
    assert_eq!(env.repo.read(&env.repo.repo, local), MIXED);
    assert_eq!(claude(&env.setup(&["--check"]).json)["ok"], false);
    assert!(actions(&env.repo.bin_dir).is_empty());
}

#[test]
fn local_opt_out_does_not_leave_the_managed_project_hook_on_remove() {
    let env = Env::new("claude-remove-under-local");
    env.copy_host_package("claude");
    env.write_bin("claude", CLAUDE);
    env.repo.init_aigit();
    let local = ".claude/settings.local.json";
    let disabled = r#"{"enabledPlugins":{"aigit-agent@aigit":false}}"#;
    for args in [&["--remove"][..], &["--remove", "--global"]] {
        assert_eq!(env.setup(&["--only", "agent"]).code, 0);
        assert!(manifest_path(&env, &env.repo.repo).exists());
        env.repo.write(&env.repo.repo, local, disabled);
        assert_eq!(claude(&env.setup(&["--check"]).json)["ok"], false);
        let out = env.setup(args);
        assert_eq!(out.code, 0, "{}", out.out);
        assert!(!env.repo.repo.join(SETTINGS).exists(), "{}", out.out);
        assert!(!manifest_path(&env, &env.repo.repo).exists());
        assert_eq!(env.repo.read(&env.repo.repo, local), disabled);
        fs::remove_file(env.repo.repo.join(local)).unwrap();
    }
}

#[test]
fn local_opt_out_stays_in_its_worktree_when_the_list_depends_on_cwd() {
    let env = Env::new("claude-local-opt-out");
    env.copy_host_package("claude");
    env.repo.init_aigit();
    let other = env.repo.root.join("other");
    let connect = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", other.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(connect.code, 0, "{}", connect.err);
    let local = ".claude/settings.local.json";
    let disabled = r#"{"enabledPlugins":{"aigit-agent@aigit":false}}"#;
    env.repo.write(&env.repo.root, SETTINGS, MIXED);
    env.repo.write(&env.repo.repo, local, disabled);
    env.write_bin(
        "claude",
        &CLAUDE.replace(
            "scope=\"user\", enabled=True",
            "scope=\"user\", enabled=not Path('.claude/settings.local.json').exists()",
        ),
    );
    let install = env.setup(&["--only", "agent"]);
    assert_eq!(install.code, 0, "{}", install.out);
    let check = env.setup(&["--check"]);
    let host = claude(&check.json);
    assert_eq!(host["scope"], "partial");
    assert_eq!(host["missing_dirs"], json!([env.repo.repo]));
    assert!(host["problem"].as_str().unwrap().contains("停用"));
    assert_eq!(
        claude(&env.setup(&["--check", "--global"]).json)["ok"],
        true
    );
    assert!(!other.join(SETTINGS).exists());
    assert_eq!(env.repo.read(&env.repo.repo, local), disabled);
    assert!(actions(&env.repo.bin_dir).is_empty());
}

#[test]
fn incomplete_list_cannot_authorize_user_removal_or_a_second_project_install() {
    let env = Env::new("claude-list-scope");
    env.copy_host_package("claude");
    env.repo.init_aigit();
    let listing = r#"[{"id":"aigit-agent@aigit","enabled":true,"projectPath":"/another"},
        {"id":"aigit-agent@aigit","scope":"user"},
        {"id":"aigit-agent@aigit","scope":"local","enabled":true}]"#;
    env.write_bin(
        "claude",
        &CLAUDE.replace(
            "print(json.dumps(result))",
            &format!("print('{0}')", listing.replace('\n', "")),
        ),
    );
    let local = ".claude/settings.local.json";
    env.repo.write(&env.repo.repo, local, MIXED);
    let install = env.setup(&["--only", "agent"]);
    assert_eq!(install.code, 0, "{}", install.out);
    let check = env.setup(&["--check"]);
    let h = claude(&check.json);
    assert_eq!(h["active_scopes"], json!(["local"]));
    assert_eq!(h["scope"], "local");
    assert_eq!(h["ok"], true);
    let global = env.setup(&["--check", "--global"]);
    assert_eq!(claude(&global.json)["ok"], false);
    env.repo.write(&env.repo.root, SETTINGS, MIXED);
    let remove = env.setup(&["--remove", "--global"]);
    assert_eq!(remove.code, 0, "{}", remove.out);
    assert_eq!(env.repo.read(&env.repo.root, SETTINGS), MIXED);
    assert_eq!(env.repo.read(&env.repo.repo, local), MIXED);
    assert!(!env.repo.repo.join(SETTINGS).exists());
    assert!(actions(&env.repo.bin_dir).is_empty());
}

#[test]
fn preenabled_project_survives_failed_removal_and_reinstall() {
    let env = Env::new("claude-preenabled-fail");
    let pkg = env.copy_host_package("claude");
    let fail = env.write_bin("claude", CLAUDE).with_extension("fail");
    env.repo.write(&env.repo.repo, SETTINGS, MIXED);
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
    assert_eq!(step(&initial.json, "host:claude")["status"], "skip");
    assert_state(true);
    assert!(actions(&env.repo.bin_dir).is_empty());

    for (op, args, error) in [
        ("uninstall", &["--remove"][..], "host_remove"),
        ("install", &install[..], "host_install"),
    ] {
        fs::write(&fail, op).unwrap();
        let failed = env.setup(args);
        assert_eq!(failed.code, 1, "{}", failed.out);
        assert_eq!(failed.json["failed_step"], "host:claude");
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
fn project_and_user_enablement_are_both_visible_without_writing() {
    let env = Env::new("claude-scopes");
    env.copy_host_package("claude");
    env.write_bin("claude", CLAUDE);
    env.repo.init_aigit();
    let other = env.repo.root.join("other");
    let connect = env.repo.aigit_raw(
        &env.repo.repo,
        &["connect", other.to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(connect.code, 0, "{}", connect.err);
    for root in [&env.repo.repo, &env.repo.root] {
        env.repo.write(root, SETTINGS, MIXED);
    }
    let install = env.setup(&["--only", "agent"]);
    assert_eq!(install.code, 0, "{}", install.out);
    for (args, scope) in [
        (&["--check"][..], "project"),
        (&["--check", "--global"][..], "global"),
    ] {
        let report = env.setup(args);
        let host = claude(&report.json);
        assert_eq!(host["scope"], scope);
        assert_eq!(host["active_scopes"], json!(["project", "global"]));
        if scope == "project" {
            let dirs = host["dirs"].as_array().unwrap();
            assert_eq!(dirs.len(), 2);
            for (dir, scopes) in [
                (&env.repo.repo, json!(["project", "global"])),
                (&other, json!(["global"])),
            ] {
                let row = dirs.iter().find(|r| r["dir"] == json!(dir)).unwrap();
                assert_eq!(row["active_scopes"], scopes);
            }
        }
    }
    assert!(actions(&env.repo.bin_dir).is_empty());
    assert!(!other.join(SETTINGS).exists());
    for root in [&env.repo.repo, &env.repo.root] {
        assert_eq!(env.repo.read(root, SETTINGS), MIXED);
    }
}

#[test]
fn marketplace_argument_follows_current_through_upgrade_and_rollback() {
    let env = UpgradeEnv::new("claude-market");
    let current = env.repo.root.join("current");
    let bin = current.join("bin");
    for dir in [&env.v1_bin, &env.v2_bin] {
        copy_tree(
            &source_hosts_dir().join("claude"),
            &dir.parent().unwrap().join("hosts/claude"),
        );
        write_exec(dir.join("claude"), CLAUDE);
    }
    symlink(env.v1_bin.parent().unwrap(), &current).unwrap();
    let setup = || {
        env.run_aigit(
            &bin,
            &env.repo.repo,
            &["setup", "--only", "agent", "--json"],
        )
    };
    let first = setup();
    assert_eq!(first.code, 0, "{}", first.out);
    let calls = actions(&bin);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0],
        json!([
            "plugin",
            "install",
            "aigit-agent",
            "--marketplace",
            current.join("hosts/claude"),
            "--scope",
            "project",
            "--json"
        ])
    );
    let market = Path::new(calls[0][4].as_str().unwrap());
    env.repo.write(&env.repo.root, MARKETS, &market_at(market));
    assert_eq!(market, current.join("hosts/claude"));
    for dir in [&env.v2_bin, &env.v1_bin, &env.v2_bin] {
        fs::remove_file(&current).unwrap();
        symlink(dir.parent().unwrap(), &current).unwrap();
        let rerun = setup();
        assert_eq!(rerun.code, 0, "{}", rerun.out);
        assert_eq!(step(&rerun.json, "host:claude")["status"], "skip");
        let check = env.run_aigit(&bin, &env.repo.repo, &["setup", "--check", "--json"]);
        assert_eq!(check.code, 0, "{}", check.out);
        assert_eq!(claude(&check.json)["package"], json!(market));
        assert_eq!(actions(&env.v1_bin), calls);
        assert!(actions(&env.v2_bin).is_empty());
        assert_eq!(
            market.canonicalize().unwrap(),
            dir.parent().unwrap().join("hosts/claude")
        );
    }
    // A previous release path is usable only while its native entry still matches.
    let old = env.v1_bin.parent().unwrap().join("hosts/claude");
    env.repo.write(&env.repo.root, MARKETS, &market_at(&old));
    let check = || env.run_aigit(&bin, &env.repo.repo, &["setup", "--check", "--json"]);
    assert_eq!(claude(&check().json)["ok"], true);
    fs::write(old.join("hooks/hooks.json"), "{}").unwrap();
    assert_eq!(claude(&check().json)["ok"], false);
    env.repo.write(&env.repo.root, MARKETS, &market_at(market));
    fs::rename(env.v1_bin.parent().unwrap(), env.repo.root.join("retired")).unwrap();
    assert!(market.join(".claude-plugin/marketplace.json").is_file());
    assert!(actions(&bin).is_empty());
}

#[test]
fn linking_only_setup_cannot_select_a_different_installations_marketplace() {
    let env = UpgradeEnv::new("claude-market-file-link");
    for bin in [&env.v1_bin, &env.v2_bin] {
        copy_tree(
            &source_hosts_dir().join("claude"),
            &bin.parent().unwrap().join("hosts/claude"),
        );
    }
    let alias = env.v2_bin.join("aigit-setup");
    fs::remove_file(&alias).unwrap();
    symlink(env.v1_bin.join("aigit-setup"), &alias).unwrap();
    write_exec(env.v2_bin.join("claude"), CLAUDE);
    let result = env.run_setup_bin(&alias, &env.v2_bin, &["--check", "--json"]);
    assert_eq!(
        claude(&result.json)["package"],
        json!(env.v1_bin.parent().unwrap().join("hosts/claude")),
        "{}",
        result.out
    );
}
