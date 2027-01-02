//! Independent package discovery through `aigit setup`.

use crate::common::{Env, setup_bin};
use aigit_test_kit::build_bin;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

const SUFFIX: &str = std::env::consts::EXE_SUFFIX;

fn install_plugin(
    env: &mut Env,
    id: &str,
    bin: &Path,
    version: &str,
    points: &[&str],
) -> (PathBuf, PathBuf) {
    let root = env.repo.root.join("independent-aigit");
    let package = root.join("plugins").join(id);
    let version_dir = package.join(version);
    let program = format!("aigit-{id}");
    let relative = format!("bin/{program}{SUFFIX}");
    let manifest_path = version_dir.join("plugin.json");
    let stable = root.join(&relative);
    fs::create_dir_all(version_dir.join("bin")).unwrap();
    fs::create_dir_all(stable.parent().unwrap()).unwrap();
    aigit_test_kit::copy_bin(bin, version_dir.join(&relative));
    aigit_test_kit::copy_bin(bin, &stable);
    fs::write(
        &manifest_path,
        json!({
            "schema": 2,
            "id": id,
            "version": version,
            "build": {"target": "test"},
            "entrypoints": [{"name": program, "path": relative}],
            "requires": {},
            "daemon": false,
            "capabilities": {"commands": [id], "points": points},
            "assets": [],
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        package.join("current.json"),
        json!({"schema": 1, "history": [version]}).to_string(),
    )
    .unwrap();
    env.repo
        .set_env("AIGIT_INSTALL_ROOT", root.to_string_lossy());
    (stable, manifest_path)
}

fn check_ok(env: &Env, args: &[&str]) -> serde_json::Value {
    let out = env.setup(args);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    assert_eq!(out.json["ok"], true);
    out.json
}

fn assert_path(value: &serde_json::Value, expected: &Path) {
    let actual = Path::new(value.as_str().unwrap());
    assert_eq!(
        actual.canonicalize().unwrap(),
        expected.canonicalize().unwrap()
    );
}

#[test]
fn setup_discovers_independent_disk_and_removes_only_registration() {
    let mut env = Env::empty("independent-disk");
    env.commit_init();
    let disk = build_bin(Path::new(setup_bin()), "aigit-disk", "aigit-disk");
    install_plugin(
        &mut env,
        "disk",
        &disk,
        env!("CARGO_PKG_VERSION"),
        &["on-event", "status"],
    );

    let setup = env.setup(&["--only", "disk"]);
    assert_eq!(setup.code, 0, "{} {}", setup.out, setup.err);
    assert_eq!(setup.json["plugins"], json!(["disk"]));
    assert_eq!(setup.json["steps"][2]["id"], "plugin:disk");

    let check = env.setup(&["--check"]);
    assert_eq!(check.code, 0, "{} {}", check.out, check.err);
    assert_eq!(check.json["ok"], true);
    let path = Path::new(check.json["plugins"][0]["path"].as_str().unwrap());
    let expected = format!("bin/aigit-disk{}", std::env::consts::EXE_SUFFIX);
    assert!(path.ends_with(Path::new(&expected)), "{path:?}");

    let direct = env
        .repo
        .aigit_raw(&env.repo.repo, &["disk", "--version", "--json"], &[], None);
    assert_eq!(direct.code, 0, "{} {}", direct.out, direct.err);
    assert_eq!(direct.json["name"], "aigit-disk");

    let remove = env.setup(&["--remove"]);
    assert_eq!(remove.code, 0, "{} {}", remove.out, remove.err);
    assert!(
        env.repo
            .root
            .join(format!(
                "independent-aigit/plugins/disk/{}/plugin.json",
                env!("CARGO_PKG_VERSION")
            ))
            .is_file()
    );
    assert!(
        env.repo
            .root
            .join(format!(
                "independent-aigit/bin/aigit-disk{}",
                std::env::consts::EXE_SUFFIX
            ))
            .is_file()
    );
    assert_ne!(
        env.repo
            .git_try(
                &env.repo.repo,
                &["config", "--local", "--get", "aigit.disk.registered"]
            )
            .code,
        0
    );
    let listed = env
        .repo
        .aigit_raw(&env.repo.repo, &["plugin", "ls", "--json"], &[], None);
    assert_eq!(listed.code, 0, "{} {}", listed.out, listed.err);
    assert_eq!(listed.json["plugins"], json!([]));
}

#[test]
fn aggregate_default_plugin_selection_stays_static() {
    let env = Env::new("aggregate-defaults");
    let setup = env.setup(&[]);
    assert_eq!(setup.code, 0, "{} {}", setup.out, setup.err);
    assert_eq!(
        setup.json["plugins"],
        json!([
            "agent",
            "run",
            "autoland",
            "notice",
            "delivery",
            "who",
            "crosscheck",
            "bigfile",
            "card",
            "mergedriver",
            "test",
            "issue",
            "sample",
            "dispatch",
            "fix",
            "line",
            "files",
            "keep",
            "disk",
            "web",
            "daemon",
            "park"
        ])
    );
}

#[test]
fn default_plugins_switch_to_independent_packages_and_honor_program_overrides() {
    let mut env = Env::new("independent-defaults");
    check_ok(&env, &[]);
    let expected = [
        ("agent", &["on-event", "status"][..]),
        ("run", &["status"][..]),
        ("autoland", &["status"][..]),
        ("notice", &["status"][..]),
        ("delivery", &[][..]),
        ("who", &["status"][..]),
        ("crosscheck", &["on-event", "status"][..]),
        ("bigfile", &["on-event", "status"][..]),
        ("card", &["status"][..]),
        ("mergedriver", &["status"][..]),
        ("test", &["on-event", "status"][..]),
        ("issue", &["on-event"][..]),
        ("sample", &[][..]),
        ("dispatch", &["status"][..]),
        ("fix", &["status"][..]),
        ("line", &["status"][..]),
        ("files", &["status"][..]),
        ("keep", &[][..]),
        ("disk", &["on-event", "status"][..]),
        ("web", &["status"][..]),
    ];
    let mut paths = Vec::new();
    for (id, points) in expected {
        let bin = env.real_bin(&format!("aigit-{id}"));
        let (stable, _) = install_plugin(&mut env, id, &bin, env!("CARGO_PKG_VERSION"), points);
        paths.push(stable);
    }
    check_ok(&env, &[]);
    let check = check_ok(&env, &["--check"]);
    for (plugin, stable) in check["plugins"].as_array().unwrap().iter().zip(paths) {
        assert_path(&plugin["path"], &stable);
        assert_eq!(plugin["registered"], true, "{plugin}");
    }

    let pin = env.real_bin("aigit-bigfile");
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            "aigit.bigfile.program",
            pin.to_str().unwrap(),
        ],
    );
    check_ok(&env, &["--only", "bigfile"]);
    let check = check_ok(&env, &["--check"]);
    assert_path(&check["plugins"][0]["path"], &pin);
}

#[test]
fn command_only_package_can_be_enabled_and_removed_without_plugin_setup_commands() {
    let mut env = Env::empty("independent-command");
    env.commit_init();
    let bin = build_bin(Path::new(setup_bin()), "aigit-platform", "aigit-platform");
    let (stable, manifest) =
        install_plugin(&mut env, "platform", &bin, env!("CARGO_PKG_VERSION"), &[]);
    check_ok(&env, &["--only", "platform"]);
    let check = check_ok(&env, &["--check"]);
    assert_path(&check["plugins"][0]["path"], &stable);
    let call = env
        .repo
        .aigit_raw(&env.repo.repo, &["platform", "--version"], &[], None);
    assert_eq!(call.code, 0, "{} {}", call.out, call.err);

    check_ok(&env, &["--remove"]);
    assert!(manifest.is_file());
    assert!(stable.is_file());
    assert_ne!(
        env.repo
            .git_try(
                &env.repo.repo,
                &["config", "--local", "--get", "aigit.platform.registered"]
            )
            .code,
        0
    );
}

#[cfg(unix)]
#[test]
fn checks_independent_release_against_its_manifest_and_rejects_an_unsupported_interface() {
    use aigit_test_kit::write_exec;

    let mut env = Env::empty("independent-version");
    env.commit_init();
    let real = build_bin(Path::new(setup_bin()), "aigit-disk", "aigit-disk");
    let script = env.repo.root.join("versioned-disk");
    let binary = real.to_str().unwrap().replace('\'', "'\\''");
    write_exec(
        &script,
        &format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then\n  echo '{{\"name\":\"aigit-disk\",\"version\":\"0.3.91\",\"commit\":\"a1234567\"}}'\n  exit 0\nfi\nexec '{binary}' \"$@\"\n"
        ),
    );
    let (_, manifest_path) =
        install_plugin(&mut env, "disk", &script, "0.3.91", &["on-event", "status"]);
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest["build"]["commit"] = json!("a1234567");
    fs::write(&manifest_path, manifest.to_string()).unwrap();

    check_ok(&env, &["--only", "disk"]);
    let check = check_ok(&env, &["--check"]);
    assert_eq!(check["plugins"][0]["version"], "0.3.91");
    assert_ne!(
        check["versions"]["aigit"]["version"],
        check["plugins"][0]["version"]
    );
    assert_eq!(check["versions"]["mismatches"], json!([]));

    manifest["build"]["commit"] = json!("b1234567");
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    let mismatch = env.setup(&["--check"]);
    assert_eq!(mismatch.code, 1, "{}", mismatch.out);
    assert_eq!(
        mismatch.json["versions"]["mismatches"][0]["program"],
        "aigit-disk"
    );
    assert_eq!(
        mismatch.json["versions"]["mismatches"][0]["expected"],
        "0.3.91 (b1234567)"
    );

    manifest["interfaces"] = json!({"kernel_request": 99});
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    let unsupported = env.setup(&["--check"]);
    assert_ne!(unsupported.code, 0, "{}", unsupported.out);
    assert_eq!(
        unsupported.json["error"], "plugin_interface",
        "{}",
        unsupported.out
    );
}
