//! Black-box setup regressions for dsh as an external, global-only v1 host.

use crate::common::{Env, step};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const PROFILES_KEY: &str = "aigit-setup.dshProfiles";
const ADAPTER: &str = "aigit-agent-hook";

fn fixture(name: &str, profiles: &str) -> Env {
    let env = Env::new(name);
    // 整仓 --check 要核对插件和新目录钩子。先装 `aigit-agent`，再单独接入 DSH。
    let setup = env.setup(&["--only", "agent"]);
    assert_eq!(setup.code, 0, "{} {}", setup.out, setup.err);
    env.copy_host_package("dsh");
    env.write_bin("dsh", include_str!("common/dsh.py"));
    env.repo.config(PROFILES_KEY, profiles);
    env
}

fn profile_manifest(env: &Env, profile: &str) -> PathBuf {
    env.repo
        .root
        .join(".dsh/profiles")
        .join(profile)
        .join("package.json")
}

fn seed_profile(env: &Env, profile: &str) {
    let path = profile_manifest(env, profile);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        r#"{"dsh":{"profile":{"bundles":["third-party"]}},"dependencies":{"third-party":"1.2.3"},"settings":{"keep":true}}"#,
    )
    .unwrap();
}

fn read_profile(env: &Env, profile: &str) -> Value {
    serde_json::from_slice(&fs::read(profile_manifest(env, profile)).unwrap()).unwrap()
}

fn dsh_host(report: &Value) -> &Value {
    report["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|host| host["name"] == "dsh" && host["external"] == true)
        .unwrap_or_else(|| panic!("missing external dsh host in {report}"))
}

fn calls(env: &Env) -> Vec<Vec<String>> {
    fs::read_to_string(env.repo.root.join("dsh.log"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn fail(env: &Env, profile: &str, action: &str) {
    fs::write(
        env.repo.root.join("dsh-fail.json"),
        json!({"profile": profile, "action": action}).to_string(),
    )
    .unwrap();
}

fn clear_failure(env: &Env) {
    let _ = fs::remove_file(env.repo.root.join("dsh-fail.json"));
}

#[test]
fn registered_dsh_invalid_profile_fails_single_and_full_checks() {
    let env = fixture("dsh-invalid-profile", "headless");
    let adapter = env.repo.bin_dir.join(ADAPTER);
    env.repo
        .config("aigit-agent.host.dsh.path", adapter.to_str().unwrap());

    let absent = env.setup(&["--check"]);
    assert_eq!(absent.code, 0, "{}", absent.out);
    assert_eq!(dsh_host(&absent.json)["installed"], false);
    assert_eq!(absent.json["host_summary"]["needs_global"], json!(["dsh"]));

    env.repo.config(PROFILES_KEY, "../outside");
    for args in [
        &["--check", "--host", "dsh"][..],
        &["--check"][..],
        &["--check", "--global", "--host", "dsh"][..],
        &["--check", "--global"][..],
    ] {
        let check = env.setup(args);
        assert_eq!(check.code, 1, "{args:?}: {} {}", check.out, check.err);
        assert_eq!(check.json["ok"], false);
        assert_eq!(check.json["hosts"].as_array().unwrap().len(), 1);
        let host = dsh_host(&check.json);
        assert_eq!(host["program"], json!(adapter));
        assert_eq!(host["ok"], false);
        assert_eq!(host["installed"], false);
        let problem = host["problem"].as_str().unwrap();
        assert!(problem.contains("../outside"), "{problem}");
        let rerun = if args.contains(&"--global") {
            "aigit setup --host dsh"
        } else {
            "aigit setup --project --host dsh"
        };
        assert!(host["hint"].as_str().unwrap().contains(rerun), "{host}");
        assert_eq!(
            check.json["problems"],
            json!([format!("额外宿主 dsh：{problem}")])
        );
        assert_eq!(check.json["host_summary"]["incomplete"], json!(["dsh"]));
        assert_eq!(check.json["host_summary"]["connected"], json!([]));
        assert_eq!(check.json["host_summary"]["needs_global"], json!([]));
    }
    // 另有候选时，已登记的 dsh 和候选共用一次只读的 global plan。
    env.fake_codex();
    let mixed = env.setup(&["--check"]);
    assert_eq!(mixed.code, 1, "{}", mixed.out);
    assert_eq!(dsh_host(&mixed.json)["ok"], false);
    assert_eq!(mixed.json["host_summary"]["incomplete"], json!(["dsh"]));
    assert_eq!(mixed.json["host_summary"]["needs_global"], json!(["codex"]));
    assert!(calls(&env).is_empty());
    assert!(!env.repo.root.join(".dsh/outside").exists());
}

#[test]
fn dsh_foreign_bundle_is_reported_and_preserved_by_check_install_and_remove() {
    let env = fixture("dsh-foreign-source", "headless");
    let adapter = env.repo.bin_dir.join(ADAPTER);
    env.repo
        .config("aigit-agent.host.dsh.path", adapter.to_str().unwrap());
    seed_profile(&env, "headless");
    let path = profile_manifest(&env, "headless");
    let mut profile = read_profile(&env, "headless");
    profile["dsh"]["profile"]["bundles"] = json!(["third-party", "aigit-agent"]);
    profile["dependencies"]["aigit-agent"] = json!("1.2.3");
    let original = serde_json::to_vec_pretty(&profile).unwrap();
    fs::write(&path, &original).unwrap();
    for args in [
        &["--check"][..],
        &["--check", "--host", "dsh"],
        &["--global", "--host", "dsh"],
        &["--remove", "--global", "--host", "dsh"],
    ] {
        let result = env.setup(args);
        assert_eq!(result.code, 1, "{args:?}: {}", result.out);
        if args.contains(&"--check") {
            let host = dsh_host(&result.json);
            assert_eq!(host["ok"], false);
            assert_eq!(result.json["host_summary"]["incomplete"], json!(["dsh"]));
            assert_eq!(result.json["host_summary"]["needs_global"], json!([]));
        } else {
            assert_eq!(result.json["error"], "extra_host_failed");
        }
        assert!(result.out.contains("headless"), "{}", result.out);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(calls(&env).is_empty());
    }
}

#[test]
fn dsh_is_global_only_uses_configured_profiles_and_uninstalls_only_its_bundle() {
    let env = fixture("dsh-external-global", "headless, web, acp");
    let wt = env.repo.connect("dsh-wt");
    for profile in ["headless", "web", "acp"] {
        seed_profile(&env, profile);
    }

    let dry = env.setup(&["--host", "dsh", "--global", "--dry-run"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(step(&dry.json, "extra-hosts")["status"], "planned");
    assert_eq!(calls(&env).len(), 0, "dsh plan must not spawn the host CLI");
    for profile in ["headless", "web", "acp"] {
        assert_eq!(
            read_profile(&env, profile)["dsh"]["profile"]["bundles"],
            json!(["third-party"])
        );
    }

    let installed = env.setup(&["--host", "dsh", "--global"]);
    assert_eq!(installed.code, 0, "{} {}", installed.out, installed.err);
    assert_eq!(installed.json["steps"].as_array().unwrap().len(), 1);
    let adapter_path = env.repo.bin_dir.join(ADAPTER);
    assert_eq!(
        env.repo.git(
            &env.repo.repo,
            &["config", "--local", "--get", "aigit-agent.host.dsh.path"]
        ),
        adapter_path.display().to_string()
    );
    let host_result = &step(&installed.json, "extra-hosts")["extra_hosts"][0];
    assert_eq!(host_result["id"], "dsh");
    assert_eq!(host_result["scopes"], json!(["global"]));
    assert_eq!(host_result["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        host_result["items"][0]["dir"],
        json!(fs::canonicalize(&env.repo.repo).unwrap())
    );
    assert_eq!(
        host_result["items"][1]["dir"],
        json!(fs::canonicalize(&wt).unwrap())
    );

    let logged = calls(&env);
    assert_eq!(
        logged.len(),
        3,
        "one global add per configured profile: {logged:?}"
    );
    let source_package = fs::canonicalize(env.repo.root.join("hosts/dsh")).unwrap();
    let expected_package =
        fs::canonicalize(env.repo.root.join(".dsh/aigit-agent-dsh/bundle")).unwrap();
    assert_ne!(expected_package, source_package);
    assert_eq!(
        read_profile(&env, "headless")["dependencies"]["aigit-agent"],
        format!("link:{}", expected_package.display())
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(expected_package.join("package.json")).unwrap())
            .unwrap()["name"],
        "aigit-agent"
    );
    let patch = fs::read_to_string(expected_package.join("cordis.patch.yml")).unwrap();
    assert!(
        patch.contains(&adapter_path.display().to_string()),
        "{patch}"
    );
    let installed_profiles: Vec<_> = logged.iter().map(|call| call[2].as_str()).collect();
    assert_eq!(installed_profiles, vec!["acp", "headless", "web"]);
    for call in &logged {
        assert_eq!(call[0], "plugin");
        assert_eq!(call[1], "--profile");
        assert_eq!(call[3], "add");
        assert_eq!(Path::new(&call[4]), expected_package);
    }
    for profile in ["headless", "web", "acp"] {
        let manifest = read_profile(&env, profile);
        assert_eq!(
            manifest["dsh"]["profile"]["bundles"],
            json!(["third-party", "aigit-agent"])
        );
        assert_eq!(
            manifest["dependencies"]["aigit-agent"],
            format!("link:{}", expected_package.display())
        );
        assert_eq!(manifest["dependencies"]["third-party"], "1.2.3");
        assert_eq!(manifest["settings"]["keep"], true);
    }

    let rerun = env.setup(&["--host", "dsh", "--global"]);
    assert_eq!(rerun.code, 0, "{} {}", rerun.out, rerun.err);
    assert_eq!(rerun.json["changed"], false);
    assert_eq!(calls(&env).len(), 3);

    for args in [
        &["--check"][..],
        &["--check", "--host", "dsh"][..],
        &["--check", "--global", "--host", "dsh"][..],
    ] {
        let check = env.setup(args);
        assert_eq!(check.code, 0, "{args:?}: {}", check.out);
        let host = dsh_host(&check.json);
        assert_eq!(host["supports_project"], false);
        assert_eq!(host["installed"], true);
        assert_eq!(host["ok"], true);
        assert_eq!(host["active_scopes"], json!(["global"]));
        assert_eq!(host["program"], json!(adapter_path));
        assert_eq!(host["dirs"].as_array().unwrap().len(), 2);
        assert!(
            host["dirs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|dir| dir["installed"] == true && dir["ok"] == true)
        );
        assert_eq!(check.json["host_summary"]["connected"], json!(["dsh"]));
    }

    let removed = env.setup(&["--remove", "--host", "dsh", "--global"]);
    assert_eq!(removed.code, 0, "{} {}", removed.out, removed.err);
    for profile in ["headless", "web", "acp"] {
        let manifest = read_profile(&env, profile);
        assert_eq!(
            manifest["dsh"]["profile"]["bundles"],
            json!(["third-party"])
        );
        assert_eq!(manifest["dependencies"], json!({"third-party": "1.2.3"}));
        assert_eq!(manifest["settings"]["keep"], true);
    }
    let project_check = env.setup(&["--check", "--host", "dsh"]);
    assert_eq!(project_check.code, 0, "{}", project_check.out);
    assert_eq!(dsh_host(&project_check.json)["installed"], false);
    assert_eq!(
        project_check.json["host_summary"]["needs_global"],
        json!(["dsh"])
    );
    let global_check = env.setup(&["--check", "--global", "--host", "dsh"]);
    assert_eq!(global_check.code, 1, "{}", global_check.out);
    assert_eq!(dsh_host(&global_check.json)["ok"], false);
    assert!(
        global_check.json["problems"][0]
            .as_str()
            .unwrap()
            .contains("尚未接入")
    );
    assert_eq!(
        env.repo.git(
            &env.repo.repo,
            &["config", "--local", "--get", "aigit-agent.host.dsh.path"]
        ),
        adapter_path.display().to_string(),
        "single-host uninstall must retain its adapter registration"
    );
    let full_remove = env.setup(&["--remove"]);
    assert_eq!(full_remove.code, 0, "{}", full_remove.out);
    assert_eq!(
        env.repo.git(
            &env.repo.repo,
            &["config", "--local", "--get", PROFILES_KEY]
        ),
        "headless, web, acp"
    );
}

#[test]
fn dsh_partial_cli_failures_preserve_profiles_and_retry_from_observed_state() {
    let env = fixture("dsh-external-recovery", "first,second");
    seed_profile(&env, "first");
    seed_profile(&env, "second");
    fail(&env, "second", "add");

    let failed_install = env.setup(&["--host", "dsh", "--global"]);
    assert_eq!(failed_install.code, 1, "{}", failed_install.out);
    assert_eq!(failed_install.json["error"], "extra_host_failed");
    assert_eq!(
        read_profile(&env, "first")["dsh"]["profile"]["bundles"],
        json!(["third-party", "aigit-agent"])
    );
    assert_eq!(
        read_profile(&env, "second")["dsh"]["profile"]["bundles"],
        json!(["third-party"])
    );
    assert_eq!(
        read_profile(&env, "second")["settings"]["keep"],
        true,
        "failed CLI operation must preserve the existing manifest"
    );

    clear_failure(&env);
    let retried = env.setup(&["--host", "dsh", "--global"]);
    assert_eq!(retried.code, 0, "{} {}", retried.out, retried.err);
    let install_calls = calls(&env);
    assert_eq!(
        install_calls.len(),
        3,
        "retry should only add the missing profile"
    );
    assert_eq!(install_calls[0][2], "first");
    assert_eq!(install_calls[0][3], "add");
    assert_eq!(install_calls[1][2], "second");
    assert_eq!(install_calls[1][3], "add");
    assert_eq!(install_calls[2][2], "second");
    assert_eq!(install_calls[2][3], "add");

    fail(&env, "first", "remove");
    let failed_remove = env.setup(&["--remove", "--host", "dsh", "--global"]);
    assert_eq!(failed_remove.code, 1, "{}", failed_remove.out);
    for profile in ["first", "second"] {
        assert!(
            read_profile(&env, profile)["dsh"]["profile"]["bundles"]
                .as_array()
                .unwrap()
                .contains(&json!("aigit-agent"))
        );
        assert_eq!(read_profile(&env, profile)["settings"]["keep"], true);
    }

    clear_failure(&env);
    let removed = env.setup(&["--remove", "--host", "dsh", "--global"]);
    assert_eq!(removed.code, 0, "{} {}", removed.out, removed.err);
    for profile in ["first", "second"] {
        assert_eq!(
            read_profile(&env, profile)["dsh"]["profile"]["bundles"],
            json!(["third-party"])
        );
    }
}
