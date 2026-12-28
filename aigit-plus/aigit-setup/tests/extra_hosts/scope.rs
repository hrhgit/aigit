use super::*;

fn canon_dirs(val: &Value, key: Option<&str>) -> Vec<String> {
    val.as_array()
        .unwrap()
        .iter()
        .map(|v| {
            let s = key.map_or_else(|| v.as_str(), |k| v[k].as_str()).unwrap();
            canon(Path::new(s))
        })
        .collect()
}

#[test]
fn worktree_invocation_covers_main_skips_deleted_and_keeps_bare() {
    let env = env_with_fake_base("extra-wt-dirs");
    env.repo.init_aigit();
    let (w1, w2) = (env.repo.connect("w1"), env.repo.connect("w2"));
    register(&env, "demo");

    // 主检出安装后删掉 w1，再从关联工作树 w2 跑 --check / --remove / 补装，始终覆盖主检出且跳过已删目录。
    assert_eq!(env.setup(&["--only", "agent"]).code, 0);
    assert_eq!(installed_count(&env, "demo"), 3);
    fs::remove_dir_all(&w1).unwrap();

    let want = vec![canon(&env.repo.repo), canon(&w2)];
    let chk_wt = env.setup_in(&w2, &["--check", "--host", "demo"]);
    assert_eq!(chk_wt.code, 0, "{} {}", chk_wt.out, chk_wt.err);
    assert_eq!(
        canon_dirs(&chk_wt.json["hosts"][0]["dirs"], Some("dir")),
        want
    );

    let rm_wt = env.setup_in(&w2, &["--remove", "--host", "demo"]);
    assert_eq!(rm_wt.code, 0, "{} {}", rm_wt.out, rm_wt.err);
    let rm_call = base_calls(&env).pop().unwrap();
    assert_eq!(canon_dirs(&rm_call["dirs"], None), want, "{rm_call}");
    let chk_main = env.setup(&["--check", "--host", "demo"]);
    assert_ne!(chk_main.code, 0, "main must be removed: {}", chk_main.out);
    assert_eq!(
        chk_main.json["hosts"][0]["missing_dirs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(env.setup_in(&w2, &["--host", "demo"]).code, 0);
    assert_eq!(env.setup(&["--check", "--host", "demo"]).code, 0);

    // 纯裸仓无工作目录：预演跳过且不调用 `aigit-agent`。
    let bare = env.repo.root.join("bare.git");
    let (repo_s, bare_s) = (env.repo.repo.to_str().unwrap(), bare.to_str().unwrap());
    env.repo
        .git(&env.repo.root, &["clone", "--bare", "-q", repo_s, bare_s]);
    env.repo.git(
        &bare,
        &[
            "config",
            "--local",
            "aigit-agent.host.demo.path",
            "/abs/demo",
        ],
    );
    let before = base_calls(&env).len();
    let bare_dry = env.setup_in(&bare, &["--dry-run", "--host", "demo"]);
    assert_eq!(bare_dry.code, 0, "{} {}", bare_dry.out, bare_dry.err);
    assert_eq!(step(&bare_dry.json, "extra-hosts")["status"], "skip");
    let bare_check = env.setup_in(&bare, &["--check", "--host", "demo"]);
    assert_eq!(bare_check.code, 0, "{}", bare_check.out);
    assert_eq!(bare_check.json["hosts"], serde_json::json!([]));
    assert_eq!(
        bare_check.json["host_summary"]["connected"],
        serde_json::json!([])
    );
    assert!(
        bare_check.json["notices"][0]
            .as_str()
            .unwrap()
            .contains("没有工作目录")
    );
    assert_eq!(base_calls(&env).len(), before);
    let global = env.setup_in(&bare, &["--check", "--global", "--host", "demo"]);
    assert_eq!(global.code, 0, "{}", global.out);
    let calls = base_calls(&env);
    assert_eq!(calls.len(), before + 1);
    assert_eq!(calls[before]["scope"], "global");
    assert_eq!(calls[before]["dirs"], serde_json::json!([]));
    assert_eq!(calls[before]["hosts"], serde_json::json!(["demo"]));
    let preview = env.setup_in(&bare, &["--dry-run", "--global", "--host", "demo"]);
    assert_eq!(preview.code, 0, "{}", preview.out);
    let preview_step = step(&preview.json, "extra-hosts");
    assert_eq!(preview_step["status"], "planned");
    assert!(
        preview_step["note"]
            .as_str()
            .unwrap()
            .contains("没有工作目录")
    );
    assert!(!preview.out.contains("0/0"));
}

#[test]
fn mixed_registrations_keep_global_only_out_of_project_batches() {
    let env = env_with_fake_base("extra-mixed-scopes");
    register(&env, "codex");
    register(&env, "demo");
    let installed = env.setup(&["--only", "agent"]);
    assert_eq!(installed.code, 0, "{}", installed.out);
    assert_eq!(
        installed.json["host_summary"]["needs_global"],
        serde_json::json!(["codex"])
    );
    let wt = env.repo.connect("new-worktree");
    wait_setup_events(&env);
    assert_eq!(installed_count(&env, "demo"), 2);
    let connected = base_calls(&env).pop().unwrap();
    assert_eq!(connected["dirs"], serde_json::json!([wt]));
    for args in [
        &["--dry-run"][..],
        &["--check"],
        &["--remove", "--dry-run"],
        &["--remove"],
    ] {
        let out = env.setup(args);
        assert_eq!(out.code, 0, "{args:?}: {}", out.out);
    }
    let calls = base_calls(&env);
    let mut project_ops = Vec::new();
    let mut probes = 0;
    for call in &calls {
        if call["scope"] == "global" {
            assert_eq!(call["hosts"], serde_json::json!(["codex"]));
            assert_eq!(call["op"], "check");
            probes += 1;
        } else {
            assert_eq!(call["hosts"], serde_json::json!(["demo"]));
            project_ops.push(call["op"].as_str().unwrap());
        }
    }
    assert_eq!(probes, 3, "{calls:?}");
    assert_eq!(
        project_ops,
        [
            "install",
            "install",
            "plan",
            "check",
            "remove_plan",
            "remove"
        ]
    );
    assert_eq!(installed_count(&env, "demo"), 0);
    assert_eq!(installed_count(&env, "codex"), 0);
}

#[test]
fn invalid_host_ids_never_suggest_impossible_host_command_and_dsh_is_external() {
    let env = env_with_fake_base("extra-bad-id-hints");
    register(&env, "Demo");
    register(&env, "dsh");
    set_flag(&env, "fail-Demo", "宿主名 Demo 无效");

    for (args, expect_cmd) in [
        (&["--only", "agent", "--dry-run"][..], "aigit setup"),
        (&["--only", "agent"][..], "aigit setup"),
        (&["--remove", "--dry-run"][..], "aigit setup --remove"),
    ] {
        let r = env.setup(args);
        assert_ne!(r.code, 0, "{args:?}: {}", r.out);
        let hint = r.json["hint"].as_str().unwrap();
        assert!(!hint.contains("--host"), "{args:?} bad hint: {hint}");
        assert!(hint.contains(expect_cmd), "{args:?} hint: {hint}");
    }
    let chk_bad = env.setup(&["--check"]);
    assert_ne!(chk_bad.code, 0, "{}", chk_bad.out);
    let hosts = chk_bad.json["hosts"].as_array().unwrap();
    let demo = hosts
        .iter()
        .find(|host| host["name"] == "Demo" && host["external"] == true)
        .unwrap();
    let hint = demo["hint"].as_str().unwrap();
    assert!(!hint.contains("--host"), "invalid id hint: {hint}");
    assert!(hint.contains("aigit setup"), "invalid id hint: {hint}");
    let dsh = hosts
        .iter()
        .find(|host| host["name"] == "dsh" && host["external"] == true)
        .unwrap_or_else(|| panic!("dsh must be reported as an external host: {}", chk_bad.json));
    assert_eq!(dsh["supports_project"], false, "{dsh}");
}
