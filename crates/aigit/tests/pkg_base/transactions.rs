use super::*;

#[test]
fn upgrade_and_rollback_use_the_target_core_protocol() {
    let tmp = TempDir::new().unwrap();
    let build = |version: &str, core_protocol: i64, plugin_protocol: i64| {
        let unit = |id: &'static str| UnitDef {
            id,
            version,
            target: TARGET,
            requires: vec![],
            daemon: false,
            points: vec![],
            script_body: version_script(id, version),
            skill_text: None,
        };
        let name = format!("bundle-{version}");
        build_bundle(
            tmp.path(),
            &name,
            version,
            &unit("core"),
            &[unit("demo")],
            &["demo"],
        );
        let dir = tmp.path().join(name);
        let release_path = dir.join("release.json");
        let mut release: Value = serde_json::from_slice(&fs::read(&release_path).unwrap()).unwrap();
        for (path, protocol, entry) in [
            ("core", core_protocol, "/core"),
            ("plugins/demo", plugin_protocol, "/plugins/demo"),
        ] {
            let path = dir.join(path);
            let manifest = path.join("plugin.json");
            let mut value: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
            value["interfaces"]["kernel_request"] = json!(protocol);
            fs::write(manifest, serde_json::to_vec(&value).unwrap()).unwrap();
            release.pointer_mut(entry).unwrap()["sha256"] = json!(tree_sha256(&path));
        }
        fs::write(release_path, serde_json::to_vec(&release).unwrap()).unwrap();
        dir
    };
    let old = build("1.0.0", 2, 2);
    let new = build("2.0.0", 3, 3);
    let mixed = build("3.0.0", 4, 3);
    let run = |args: &[&str]| run_aigit(tmp.path(), tmp.path(), args, &[]);
    let apply = |source: &Path, only: Option<&str>| {
        let mut args = vec![
            "plugins",
            "apply",
            "--from",
            source.to_str().unwrap(),
            "--json",
        ];
        if let Some(id) = only {
            args.extend(["--only", id]);
        }
        run(&args)
    };
    assert!(apply(&old, None).0);
    for (source, only) in [(&new, Some("core")), (&new, Some("demo")), (&mixed, None)] {
        let (ok, value, raw) = apply(source, only);
        assert!(!ok && value["error"] == "plugin_interface", "{raw}");
    }
    let (ok, _, raw) = apply(&new, None);
    assert!(ok, "{raw}");
    assert!(run(&["plugins", "check", "--json"]).0);
    let (ok, value, raw) = run(&["plugins", "rollback", "demo", "--json"]);
    assert!(!ok && value["error"] == "plugin_interface", "{raw}");
    assert!(run(&["plugins", "rollback", "--json"]).0);
    assert!(run(&["plugins", "check", "--json"]).0);
}

#[test]
fn no_downgrade_mid_tx_rollback_explicit_rollback_and_skills_protection() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let pkgs = tmp.path().join("pkgs");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&pkgs).unwrap();

    let make = |ver: &str, skill: &str| {
        let core = UnitDef {
            id: "core",
            version: ver,
            target: TARGET,
            requires: vec![],
            daemon: false,
            points: vec![],
            script_body: version_script("core", ver),
            skill_text: Some(skill),
        };
        let card = UnitDef {
            id: "card",
            version: ver,
            target: TARGET,
            requires: vec![],
            daemon: false,
            points: vec!["status"],
            script_body: version_script("card", ver),
            skill_text: None,
        };
        let web = UnitDef {
            id: "web",
            version: ver,
            target: TARGET,
            requires: vec![("card", "^0.4.0")],
            daemon: false,
            points: vec!["status"],
            script_body: version_script("web", ver),
            skill_text: None,
        };
        build_bundle(
            &pkgs,
            &format!("b-{ver}"),
            ver,
            &core,
            &[card, web],
            &["card", "web"],
        )
    };

    let b0 = make("0.4.0", "# skill v0\n");
    let b1 = make("0.4.1", "# skill v1\n");
    let b2 = make("0.4.2", "# skill v2\n");
    let b3 = make("0.4.3", "# skill v3\n");

    // 1. 安装 0.4.1。
    let (ok, _, raw) = run_aigit(
        &home,
        &work,
        &["plugins", "apply", "--from", b1.to_str().unwrap(), "--json"],
        &[],
    );
    assert!(ok, "install 0.4.1 failed: {raw}");
    let skill_file = home.join("skills-out/aigit/SKILL.md");
    assert_eq!(fs::read_to_string(&skill_file).unwrap(), "# skill v1\n");

    // 2. 用更旧的 0.4.0 apply：默认不降级。
    let (ok, val, raw) = run_aigit(
        &home,
        &work,
        &["plugins", "apply", "--from", b0.to_str().unwrap(), "--json"],
        &[],
    );
    assert!(ok, "apply older failed: {raw}");
    assert_eq!(val["applied"].as_array().unwrap().len(), 0);

    // 3. 升级到 0.4.2 时在切换 web 处注入失败：整批回滚，core/card/web 均保持 0.4.1。
    let (ok, err_val, _) = run_aigit(
        &home,
        &work,
        &["plugins", "apply", "--from", b2.to_str().unwrap(), "--json"],
        &[("AIGIT_PKG_FAIL_SWITCH", "web")],
    );
    assert!(!ok && err_val["error"] == "switch", "{err_val}");
    let (_, list_val, _) = run_aigit(&home, &work, &["plugins", "list", "--json"], &[]);
    for u in list_val["units"].as_array().unwrap() {
        assert_eq!(u["version"], "0.4.1", "unit must roll back to 0.4.1: {u}");
    }

    // 写入整批回退记录失败时，也必须恢复已发布的入口和版本记录。
    let root = home.join(".local/aigit");
    let tx = root.join("tx.json");
    fs::remove_file(&tx).unwrap();
    fs::create_dir(&tx).unwrap();
    let (ok, _, _) = run_aigit(
        &home,
        &work,
        &["plugins", "apply", "--from", b2.to_str().unwrap(), "--json"],
        &[],
    );
    assert!(!ok);
    assert_eq!(
        fs::read(root.join("bin/aigit")).unwrap(),
        fs::read(root.join("core/0.4.1/bin/aigit")).unwrap()
    );
    let (_, list, _) = run_aigit(&home, &work, &["plugins", "list", "--json"], &[]);
    assert!(
        list["units"]
            .as_array()
            .unwrap()
            .iter()
            .all(|u| u["version"] == "0.4.1")
    );
    fs::remove_dir(&tx).unwrap();

    // 4. 正常升级到 0.4.2，技能随之更新；随后整批 rollback 回到 0.4.1。
    let (ok, _, raw) = run_aigit(
        &home,
        &work,
        &["plugins", "apply", "--from", b2.to_str().unwrap(), "--json"],
        &[],
    );
    assert!(ok, "upgrade 0.4.2 failed: {raw}");
    assert_eq!(fs::read_to_string(&skill_file).unwrap(), "# skill v2\n");

    let (ok, _, _) = run_aigit(
        &home,
        &work,
        &["plugins", "rollback", "--json"],
        &[("AIGIT_PKG_FAIL_SWITCH", "card")],
    );
    assert!(!ok && tx.is_file());
    let (_, list, _) = run_aigit(&home, &work, &["plugins", "list", "--json"], &[]);
    assert!(
        list["units"]
            .as_array()
            .unwrap()
            .iter()
            .all(|u| u["version"] == "0.4.2")
    );
    let (ok, rb_val, raw) = run_aigit(&home, &work, &["plugins", "rollback", "--json"], &[]);
    assert!(ok, "batch rollback failed: {raw}");
    assert_eq!(rb_val["items"].as_array().unwrap().len(), 3);
    assert_eq!(fs::read_to_string(&skill_file).unwrap(), "# skill v1\n");
    let (_, list_val, _) = run_aigit(&home, &work, &["plugins", "list", "--json"], &[]);
    for u in list_val["units"].as_array().unwrap() {
        assert_eq!(u["version"], "0.4.1", "rollback must restore 0.4.1: {u}");
    }

    // 5. 手改技能后升到 0.4.3：受保护跳过，不覆盖用户修改。
    fs::write(&skill_file, "# user customized skill\n").unwrap();
    let (ok, val, raw) = run_aigit(
        &home,
        &work,
        &["plugins", "apply", "--from", b3.to_str().unwrap(), "--json"],
        &[],
    );
    assert!(ok, "upgrade 0.4.3 failed: {raw}");
    assert_eq!(
        fs::read_to_string(&skill_file).unwrap(),
        "# user customized skill\n"
    );
    assert_eq!(val["skills"][0]["status"], "skipped");
}

#[test]
fn multi_repo_upgrade_aligns_registrations_checks_running_daemon_and_prunes_gone() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let pkgs = tmp.path().join("pkgs");
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    let repo_gone = tmp.path().join("repo-gone");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&pkgs).unwrap();

    for r in [&repo_a, &repo_b, &repo_gone] {
        init_git_repo(&home, r);
        let (ok, _, raw) = run_aigit(&home, r, &["init", "--json"], &[]);
        assert!(ok, "aigit init failed in {}: {raw}", r.display());
    }

    // 构造带真实 `install`/`status`/`stop`/`start` 行为的模拟 card 与常驻 web 插件。
    let card_script = |ver: &str, register_on_write: bool| {
        let extra = if register_on_write {
            "git config --local aigit-agent.onWrite.card v1\n"
        } else {
            ""
        };
        format!(
            r#"cmd="$1"
case "$cmd" in
  install)
    git config --local aigit.card.version "{ver}"
    {extra}echo '{{"ok":true,"changed":true}}'
    ;;
  status)
    echo '{{"ok":true,"installed":true}}'
    ;;
  *)
    echo "card {ver}"
    ;;
esac
"#
        )
    };
    let web_script = |ver: &str, pid: u64| {
        format!(
            r#"cmd="$1"
state="$(git rev-parse --git-common-dir)/web-stub-state"
case "$cmd" in
  install)
    git config --local aigit.web.version "{ver}"
    echo '{{"ok":true,"changed":true}}'
    ;;
  status)
    if [ -f "$state" ]; then
      printf '%s' "{ver}" > "$state"
      echo '{{"ok":true,"installed":true,"running":true,"daemon_outdated":false,"pid":{pid}}}'
    else
      echo '{{"ok":true,"installed":true,"running":false,"daemon_outdated":false}}'
    fi
    ;;
  stop)
    touch "$state.unexpected"
    exit 1
    ;;
  start)
    test ! -f "$state" || touch "$state.unexpected"
    printf '%s' "{ver}" > "$state"
    printf '{{"ok":true,"running":true,"pid":{pid},"version":"{ver}"}}\n'
    ;;
  *)
    echo "web {ver}"
    ;;
esac
"#
        )
    };

    let make_bundle = |ver: &str, on_write: bool, pid: u64| {
        let core = UnitDef {
            id: "core",
            version: ver,
            target: TARGET,
            requires: vec![],
            daemon: false,
            points: vec![],
            script_body: version_script("core", ver),
            skill_text: None,
        };
        let card = UnitDef {
            id: "card",
            version: ver,
            target: TARGET,
            requires: vec![],
            daemon: false,
            points: vec!["status"],
            script_body: card_script(ver, on_write),
            skill_text: None,
        };
        let web = UnitDef {
            id: "web",
            version: ver,
            target: TARGET,
            requires: vec![("card", "^0.4.0")],
            daemon: true,
            points: vec!["status"],
            script_body: web_script(ver, pid),
            skill_text: None,
        };
        build_bundle(
            &pkgs,
            &format!("mb-{ver}"),
            ver,
            &core,
            &[card, web],
            &["card", "web"],
        )
    };

    let b1 = make_bundle("0.4.1", false, 1001);
    let b2 = make_bundle("0.4.2", true, 2002);

    // 1. 安装 v1（只装插件，不动当前测试二进制 aigit）。
    let (ok, _, raw) = run_aigit(
        &home,
        &repo_a,
        &[
            "plugins",
            "apply",
            "--from",
            b1.to_str().unwrap(),
            "--only",
            "card,web",
            "--json",
        ],
        &[],
    );
    assert!(ok, "install v1 failed: {raw}");

    // 2. 在 repo_a 和 repo_b 中登记 card 与 web，只在 repo_a 中启动常驻 web。
    for r in [&repo_a, &repo_b] {
        for p in ["card", "web"] {
            let (ok, _, raw) =
                run_aigit(&home, r, &["plugin", "add", p, "--status", "--json"], &[]);
            assert!(ok, "plugin add {p} failed: {raw}");
        }
    }
    let (ok, _, raw) = run_aigit(&home, &repo_a, &["web", "start", "--json"], &[]);
    assert!(ok, "web start failed: {raw}");
    assert_eq!(
        fs::read_to_string(repo_a.join(".git/web-stub-state")).unwrap(),
        "0.4.1"
    );

    // 3. 删除第三座仓库 repo_gone，验证升级时安全清理失效记录且不阻塞其余两座仓库。
    fs::remove_dir_all(&repo_gone).unwrap();

    // 4. 升级到 v2：两座仓库自动补齐 onWrite 新登记，repo_a 的 web 自动热切到 0.4.2，repo_b 不误启动。
    let (ok, val, raw) = run_aigit(
        &home,
        &repo_a,
        &[
            "plugins",
            "apply",
            "--from",
            b2.to_str().unwrap(),
            "--only",
            "card,web",
            "--json",
        ],
        &[],
    );
    assert!(ok, "upgrade v2 failed: {raw}");
    assert_eq!(val["repos"]["pruned"].as_array().unwrap().len(), 1, "{val}");
    assert_eq!(val["repos"]["synced"].as_array().unwrap().len(), 2, "{val}");

    for r in [&repo_a, &repo_b] {
        let on_write = Command::new("git")
            .current_dir(r)
            .args(["config", "--local", "--get", "aigit-agent.onWrite.card"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&on_write.stdout).trim(),
            "v1",
            "repo {} must pick up new onWrite registration",
            r.display()
        );
    }
    assert_eq!(
        fs::read_to_string(repo_a.join(".git/web-stub-state")).unwrap(),
        "0.4.2",
        "running daemon in repo_a must hot-swap to 0.4.2"
    );
    assert!(
        !repo_b.join(".git/web-stub-state").exists(),
        "stopped daemon in repo_b must stay stopped"
    );

    // 5. 整批回退：repo_a 的常驻 web 自动切回 0.4.1。
    let (ok, rb, raw) = run_aigit(&home, &repo_a, &["plugins", "rollback", "--json"], &[]);
    assert!(ok, "rollback failed: {raw}");
    assert_eq!(
        fs::read_to_string(repo_a.join(".git/web-stub-state")).unwrap(),
        "0.4.1",
        "rollback must hand off to 0.4.1: {rb}"
    );
    assert!(!repo_a.join(".git/web-stub-state.unexpected").exists());
}
