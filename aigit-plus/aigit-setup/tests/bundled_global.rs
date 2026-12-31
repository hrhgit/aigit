//! 使用真实 `aigit-agent` 和随包适配器、隔离的原生 CLI，验证全局安装与仓库登记的边界。

use crate::common::{Env, step, wait_setup_events};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

const KEY: &str = "aigit-agent.host.codex.path";

fn registered(env: &Env, repo: &Path) -> bool {
    let result = env
        .repo
        .git_try(repo, &["config", "--local", "--get-all", KEY]);
    match result.code {
        0 => {
            assert_eq!(
                result.out.trim(),
                env.repo.bin_dir.join("aigit-agent-codex").to_str().unwrap()
            );
            true
        }
        1 => false,
        _ => panic!("{}", result.err),
    }
}

fn host(report: &Value) -> &Value {
    let hosts = report["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 1, "{report}");
    let host = &hosts[0];
    assert_eq!(host["name"], "codex");
    assert_eq!(host["external"], true);
    assert_eq!(host["supports_project"], false);
    host
}

#[test]
fn project_setup_registers_an_existing_global_install_only_when_still_present() {
    let env = Env::new("bundled-global-register");
    let log = env.fake_codex();
    let root = &env.repo.repo;
    let second = env.repo.root.join("another checkout");
    fs::create_dir(&second).unwrap();
    env.repo.git(&second, &["init", "-q", "-b", "main"]);
    let single = ["--host", "codex"];
    let dry = ["--host", "codex", "--dry-run"];
    let check = ["--host", "codex", "--check"];
    let install = ["--host", "codex", "--global"];
    let remove = ["--host", "codex", "--global", "--remove"];

    let initial = env.setup(&dry);
    assert_eq!(initial.code, 0, "{}", initial.out);
    let s = step(&initial.json, "extra-hosts");
    assert_eq!(s["status"], "skip");
    assert_eq!(s["affects"], json!([]));
    assert_eq!(s["extra_hosts"][0]["items"][0]["changed"], false);
    assert!(!s["command"].as_str().unwrap().contains(KEY));
    let skipped = env.setup(&single);
    assert_eq!(skipped.code, 0, "{}", skipped.out);
    assert_eq!(skipped.json["changed"], false);
    let empty = env.setup(&check);
    assert_eq!(empty.code, 0, "{}", empty.out);
    assert_eq!(host(&empty.json)["installed"], false);
    assert_eq!(empty.json["host_summary"]["needs_global"], json!(["codex"]));
    assert_eq!(empty.json["host_summary"]["codex_needs_trust"], false);
    assert!(!registered(&env, root));
    assert!(!env.repo.root.join(".codex").exists() && !log.exists());

    let first = env.setup(&install);
    assert_eq!(first.code, 0, "{}", first.out);
    assert!(registered(&env, root));
    let preview = env.setup_in(&second, &dry);
    let plan = step(&preview.json, "extra-hosts");
    assert_eq!(plan["status"], "planned", "{}", preview.out);
    assert_eq!(plan["affects"], json!([format!(".git/config ({KEY})")]));
    assert!(
        plan["command"]
            .as_str()
            .unwrap()
            .contains(env.repo.bin_dir.join("aigit-agent-codex").to_str().unwrap())
    );
    let missing = env.setup_in(&second, &check);
    assert_eq!(missing.code, 1, "{}", missing.out);
    assert!(
        host(&missing.json)["problem"]
            .as_str()
            .unwrap()
            .contains(KEY)
    );
    assert!(!registered(&env, &second));

    assert_eq!(env.setup(&remove).code, 0);
    let stale = env.setup_in(&second, &single);
    assert_eq!(stale.code, 0, "{}", stale.out);
    assert_eq!(stale.json["changed"], false);
    assert!(!registered(&env, &second));
    assert_eq!(env.setup(&install).code, 0);
    let calls = fs::read(&log).unwrap();
    let added = env.setup_in(&second, &["--only", "agent"]);
    assert_eq!(added.code, 0, "{}", added.out);
    assert!(registered(&env, &second));
    assert_eq!(step(&added.json, "extra-hosts")["changed"], true);
    assert_eq!(env.setup_in(&second, &single).json["changed"], false);
    assert_eq!(
        env.setup_in(&second, &["--remove", "--host", "codex"]).code,
        0
    );
    assert!(registered(&env, &second));
    assert_eq!(env.setup_in(&second, &check).code, 0);
    assert_eq!(fs::read(&log).unwrap(), calls);
}

#[test]
fn registered_global_host_is_visible_from_each_worktree_and_never_installed_on_connect() {
    let env = Env::new("bundled-global-connect");
    let log = env.fake_codex();
    let initial = env.setup(&["--only", "agent", "--global"]);
    assert_eq!(initial.code, 0, "{}", initial.out);
    let before = fs::read(&log).unwrap();
    let wt = env.repo.connect("linked");
    wait_setup_events(&env);
    assert_eq!(env.setup(&["status"]).json["alarms"], json!([]));
    for dir in [&env.repo.repo, &wt] {
        for args in [
            &["--check"][..],
            &["--global", "--host", "codex", "--check"],
        ] {
            let checked = env.setup_in(dir, args);
            assert_eq!(checked.code, 0, "{}", checked.out);
            let h = host(&checked.json);
            assert_eq!(h["scope"], "global");
            assert_eq!(h["active_scopes"], json!(["global"]));
            assert_eq!(
                h["program"],
                json!(env.repo.bin_dir.join("aigit-agent-codex"))
            );
            let dirs = h["dirs"].as_array().unwrap();
            assert_eq!(dirs.len(), 2);
            for item in dirs {
                assert_eq!(item["active_scopes"], json!(["global"]));
                assert_eq!(item["installed"], true);
            }
            assert_eq!(checked.json["host_summary"]["connected"], json!(["codex"]));
            assert_eq!(checked.json["host_summary"]["codex_needs_trust"], false);
        }
    }
    let removed = env.setup(&["--remove"]);
    assert_eq!(removed.code, 0, "{}", removed.out);
    assert!(registered(&env, &wt));
    assert_eq!(fs::read(&log).unwrap(), before);
}

#[test]
fn foreign_market_and_old_hook_block_registration_and_preserve_user_files() {
    let env = Env::new("bundled-protect");
    let log = env.fake_codex();
    let home = env.repo.root.join(".codex");
    fs::create_dir(&home).unwrap();
    let config = home.join("config.toml");
    let user = "# user\n[plugins.\"other@demo\"]\nenabled = true\n";
    for conflict in [
        "[marketplaces.aigit]\nsource_type = 'local'\nsource = '/foreign'\n",
        "[[hooks.Stop]]\ncommand = 'aigit-agent hook codex Stop'\n",
    ] {
        let original = format!("{user}{conflict}");
        fs::write(&config, &original).unwrap();
        for args in [
            &["--dry-run"][..],
            &[],
            &["--check"],
            &["--global"],
            &["--global", "--dry-run"],
        ] {
            let mut cmd = vec!["--host", "codex"];
            cmd.extend_from_slice(args);
            let result = env.setup(&cmd);
            assert_eq!(result.code, 1, "{cmd:?}: {}", result.out);
            assert!(!registered(&env, &env.repo.repo));
            assert_eq!(fs::read_to_string(&config).unwrap(), original);
            assert!(!log.exists());
        }
    }
    fs::write(&config, user).unwrap();
    assert_eq!(env.setup(&["--host", "codex", "--global"]).code, 0);
    let mixed = fs::read_to_string(&config).unwrap();
    assert!(mixed.starts_with(user));
    let foreign = mixed.replace("source_type = \"local\"", "source_type = \"git\"");
    fs::write(&config, &foreign).unwrap();
    let before = fs::read(&log).unwrap();
    let remove = ["--host", "codex", "--global", "--remove"];
    assert_eq!(env.setup(&remove).code, 1);
    assert_eq!(fs::read_to_string(&config).unwrap(), foreign);
    assert_eq!(fs::read(&log).unwrap(), before);
    fs::write(&config, mixed).unwrap();
    assert_eq!(env.setup(&remove).code, 0);
    assert_eq!(fs::read_to_string(&config).unwrap(), user);
}
