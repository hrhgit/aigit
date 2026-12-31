use super::*;

fn native() -> Option<(Sandbox, PathBuf)> {
    if std::env::var_os("AIGIT_TEST_LONG").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return None;
    }
    let Some(cli) = platform::on_path("codex") else {
        eprintln!("codex CLI unavailable, skipping local marketplace smoke test");
        return None;
    };
    let mut lab = Sandbox::new();
    lab.path = std::env::var_os("PATH").unwrap();
    Some((lab, cli))
}

fn list(lab: &Sandbox, cli: &Path, args: &[&str]) -> Value {
    let out = lab
        .command(cli)
        .arg("plugin")
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn assert_removed(lab: &Sandbox) {
    assert!(!lab.home.join(SOURCE).exists());
    assert!(!lab.home.join(CACHE).parent().unwrap().exists());
    assert_eq!(
        fs::read_to_string(lab.home.join("config.toml")).unwrap(),
        USER_CONFIG
    );
}

enum Missing {
    Key,
    Cache,
}

fn interrupt(lab: &Sandbox, missing: Missing) {
    let config = lab.home.join("config.toml");
    match missing {
        Missing::Key => {
            let installed = fs::read_to_string(&config).unwrap();
            let (before_key, _) = installed.split_once("\n[plugins.").unwrap();
            fs::write(config, before_key).unwrap();
            lab.verify_hooks();
        }
        Missing::Cache => {
            fs::rename(
                lab.home.join(CACHE).parent().unwrap(),
                lab.root.path().join("detached-cache"),
            )
            .unwrap();
            assert!(
                fs::read_to_string(config)
                    .unwrap()
                    .contains("aigit-agent@aigit")
            );
        }
    }
    lab.call("check", false, false);
}

fn remove_interrupted(lab: &Sandbox, missing: Missing) {
    fs::create_dir(&lab.home).unwrap();
    fs::write(lab.home.join("config.toml"), USER_CONFIG).unwrap();
    lab.call("install", true, true);
    interrupt(lab, missing);
    lab.call("remove_plan", false, true);
    lab.call("remove", false, true);
    lab.call("remove", false, false);
    assert_removed(lab);
}

#[test]
fn remove_directly_after_either_interrupted_native_update() {
    for missing in [Missing::Cache, Missing::Key] {
        let lab = Sandbox::new();
        remove_interrupted(&lab, missing);
        assert_eq!(lab.calls(), 4);
    }
}

#[test]
fn real_codex_cli_removes_each_interrupted_install_without_reinstalling() {
    for missing in [Missing::Cache, Missing::Key] {
        let Some((lab, cli)) = native() else { return };
        remove_interrupted(&lab, missing);
        assert_eq!(list(&lab, &cli, &["list"])["installed"], json!([]));
        assert_eq!(
            list(&lab, &cli, &["marketplace", "list"])["marketplaces"],
            json!([])
        );
    }
}

#[test]
fn real_codex_keeps_approval_on_upgrade_but_requires_review_after_a_move() {
    let Some((mut lab, cli)) = native() else {
        return;
    };
    lab.call("install", true, true);
    let home = lab.home.canonicalize().unwrap();
    let listed = aigit_host_codex::listed_hooks(&cli, &home).unwrap();
    let hooks = listed["data"][0]["hooks"].as_array().unwrap();
    assert_eq!(hooks.len(), 8);
    // Only the disposable home and its generated test commands are approved.
    let config = home.join("config.toml");
    let mut approved = fs::read_to_string(&config).unwrap();
    for hook in hooks {
        assert_eq!(hook["pluginId"], "aigit-agent@aigit");
        assert_eq!(hook["trustStatus"], "untrusted");
        let (command, content) = hook["currentHash"]
            .as_str()
            .unwrap()
            .split_once('/')
            .unwrap();
        approved.push_str(&format!(
            "\n[hooks.state.{}]\ntrusted_hash = \"{command}\"\ntrusted_content_hash = \"{content}\"\n",
            hook["key"]
        ));
    }
    fs::write(&config, &approved).unwrap();
    let next = lab.root.path().join("upgrade");
    fs::copy(agent_codex_bin(), &next).unwrap();
    fs::remove_file(&lab.program).unwrap();
    symlink(&next, &lab.program).unwrap();
    lab.call("install", true, false);
    assert_eq!(lab.call("check", true, false)["notices"], json!([]));
    assert_eq!(fs::read_to_string(&config).unwrap(), approved);

    lab.program = home.parent().unwrap().join("aigit-agent-codex");
    symlink(&next, &lab.program).unwrap();
    lab.call("install", true, true);
    let check = lab.call("check", true, false);
    assert_eq!(
        check["notices"][0]["code"], "hook_trust_required",
        "{check}"
    );
    assert!(
        check["message"].as_str().unwrap().contains("modified"),
        "{check}"
    );
}

#[test]
fn real_codex_cli_lists_the_bound_market_and_removes_both_registrations_offline() {
    let Some((lab, cli)) = native() else { return };
    lab.call("plan", false, true);
    assert!(!lab.home.exists());
    fs::create_dir(&lab.home).unwrap();
    fs::write(lab.home.join("config.toml"), USER_CONFIG).unwrap();
    lab.call("install", true, true);
    lab.call("install", true, false);
    let check = lab.call("check", true, false);
    assert_eq!(
        check["notices"][0]["code"], "hook_trust_required",
        "{check}"
    );
    lab.verify_hooks();
    let markets = list(&lab, &cli, &["marketplace", "list"]);
    let market = &markets["marketplaces"][0];
    assert_eq!(market["name"], "aigit");
    assert_eq!(
        market["root"],
        json!(lab.home.join(SOURCE).canonicalize().unwrap())
    );
    let entries = list(&lab, &cli, &["list"]);
    let installed = entries["installed"].as_array().unwrap();
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0]["pluginId"], "aigit-agent@aigit");
    assert_eq!(installed[0]["enabled"], true);
    assert_eq!(installed[0]["source"]["path"], market["root"]);
    for missing in [Missing::Key, Missing::Cache] {
        interrupt(&lab, missing);
        lab.call("install", true, true);
        lab.verify_hooks();
    }
    lab.call("remove_plan", true, true);
    lab.call("remove", false, true);
    lab.call("remove", false, false);
    assert_eq!(list(&lab, &cli, &["list"])["installed"], json!([]));
    assert_eq!(
        list(&lab, &cli, &["marketplace", "list"])["marketplaces"],
        json!([])
    );
    assert_removed(&lab);
}

fn redundant_home(mut lab: Sandbox) {
    let home = lab.home.clone();
    lab.home = lab.root.path().join("./codex home");
    assert_ne!(lab.home.as_os_str(), home.as_os_str());
    let plan = lab.call("plan", false, true);
    assert!(!home.exists());
    assert!(
        plan["affects"]
            .as_array()
            .unwrap()
            .contains(&json!(home.join(SOURCE)))
    );
    lab.call("install", true, true);
    lab.verify_hooks();
    lab.home = home;
    lab.call("check", true, false);
    fs::create_dir(lab.root.path().join("sub")).unwrap();
    lab.home = lab.root.path().join("sub/../codex home");
    lab.call("install", true, false);
    lab.call("check", true, false);
    lab.home = lab.root.path().join("./codex home");
    lab.call("remove_plan", true, true);
    lab.call("remove", false, true);
    assert!(!lab.home.join(SOURCE).exists());
}

#[test]
fn home_path_spelling_can_change_between_calls() {
    redundant_home(Sandbox::new());
}

#[test]
fn real_codex_cli_handles_dot_in_initial_and_subsequent_home_paths() {
    let Some((lab, _)) = native() else { return };
    redundant_home(lab);
}

#[test]
fn home_normalization_cannot_skip_links_or_reinterpret_foreign_sources() {
    let mut lab = Sandbox::new();
    let target = lab.root.path().join("private");
    fs::create_dir(&target).unwrap();
    let link = lab.root.path().join("alias");
    symlink(&target, &link).unwrap();
    for path in ["alias", "alias/home", "alias/../other", "missing/../alias"] {
        lab.home = lab.root.path().join(path);
        for op in ["plan", "install", "check", "remove_plan", "remove"] {
            lab.reject(op);
        }
    }
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    assert_eq!(lab.calls(), 0);
    lab.home = lab.root.path().join("./private");
    lab.call("install", true, true);
    let path = target.join("config.toml");
    let foreign = fs::read_to_string(&path)
        .unwrap()
        .replace("/private/", "/alias/");
    fs::write(&path, &foreign).unwrap();
    for op in ["plan", "install", "check", "remove_plan", "remove"] {
        lab.reject(op);
    }
    assert_eq!(fs::read_to_string(path).unwrap(), foreign);
    assert_eq!(lab.calls(), 2);
}
