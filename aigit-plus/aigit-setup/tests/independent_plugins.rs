//! Independent package discovery through `aigit setup`.

mod common;

use aigit_plugin_kit::testing::build_bin;
use common::{Env, SETUP_BIN};
use serde_json::json;
use std::fs;
use std::path::Path;

fn install_disk_package(env: &mut Env) {
    let root = env.repo.root.join("independent-aigit");
    let version_dir = root.join("plugins/disk/0.3.0");
    fs::create_dir_all(version_dir.join("bin")).unwrap();
    let disk = build_bin(Path::new(SETUP_BIN), "aigit-disk", "aigit-disk");
    fs::copy(disk, version_dir.join("bin/aigit-disk")).unwrap();
    fs::write(
        version_dir.join("plugin.json"),
        json!({
            "schema": 1,
            "id": "disk",
            "version": "0.3.0",
            "build": {"target": "test"},
            "entrypoints": [{"name": "aigit-disk", "path": "bin/aigit-disk"}],
            "capabilities": {"commands": ["disk"], "points": ["on-event", "status"]},
            "assets": []
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        root.join("plugins/disk/current.json"),
        r#"{"schema":1,"history":["0.3.0"]}"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("plugins/disk/current/bin")).unwrap();
    fs::copy(
        version_dir.join("bin/aigit-disk"),
        root.join("plugins/disk/current/bin/aigit-disk"),
    )
    .unwrap();
    env.repo
        .set_env("AIGIT_INSTALL_ROOT", root.display().to_string());
}

#[test]
fn setup_discovers_independent_disk_and_removes_only_registration() {
    let mut env = Env::empty("independent-disk");
    env.commit_init();
    install_disk_package(&mut env);

    let setup = env.setup(&["--only", "disk"]);
    assert_eq!(setup.code, 0, "{} {}", setup.out, setup.err);
    assert_eq!(setup.json["plugins"], json!(["disk"]));
    assert_eq!(setup.json["steps"][2]["id"], "plugin:disk");

    let check = env.setup(&["--check"]);
    assert_eq!(check.code, 0, "{} {}", check.out, check.err);
    assert_eq!(check.json["ok"], true);
    let path = Path::new(check.json["plugins"][0]["path"].as_str().unwrap());
    let expected = format!("current/bin/aigit-disk{}", std::env::consts::EXE_SUFFIX);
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
            .join("independent-aigit/plugins/disk/0.3.0/plugin.json")
            .is_file()
    );
    assert!(
        env.repo
            .root
            .join(format!(
                "independent-aigit/plugins/disk/current/bin/aigit-disk{}",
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

    let gone = env
        .repo
        .aigit_raw(&env.repo.repo, &["disk", "--version", "--json"], &[], None);
    assert_ne!(
        gone.code, 0,
        "removed setup registration still dispatches: {}",
        gone.out
    );
}

#[test]
fn aggregate_default_plugin_selection_stays_static() {
    let env = Env::new("aggregate-defaults");
    let setup = env.setup(&[]);
    assert_eq!(setup.code, 0, "{} {}", setup.out, setup.err);
    assert_eq!(
        setup.json["plugins"],
        json!(["agent", "crosscheck", "bigfile", "mergedriver", "test"])
    );
}
