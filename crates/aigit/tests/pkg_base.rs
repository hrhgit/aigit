//! 统一插件管理底座（`aigit plugins`）端到端验收测试。

use aigit_core::platform;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

fn aigit_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit")
}
const TARGET: &str = env!("AIGIT_BUILD_TARGET");

struct UnitDef<'a> {
    id: &'a str,
    version: &'a str,
    target: &'a str,
    requires: Vec<(&'a str, &'a str)>,
    daemon: bool,
    points: Vec<&'a str>,
    script_body: String,
    skill_text: Option<&'a str>,
}

fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn tree_sha256(root: &Path) -> String {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else if path.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push(rel);
            }
        }
    }
    let mut files = Vec::new();
    walk(root, root, &mut files);
    files.sort();
    let mut hash = Sha256::new();
    for rel in files {
        hash.update(rel.as_bytes());
        hash.update([0u8]);
        hash.update(fs::read(root.join(&rel)).unwrap());
        hash.update([0u8]);
    }
    hex_lower(&hash.finalize())
}

fn write_unit_dir(dir: &Path, unit: &UnitDef<'_>) -> String {
    fs::create_dir_all(dir.join("bin")).unwrap();
    let bin_name = if unit.id == "core" {
        "aigit".to_string()
    } else {
        format!("aigit-{}", unit.id)
    };
    let exe_name = format!("{bin_name}{}", std::env::consts::EXE_SUFFIX);
    let exe_path = dir.join("bin").join(&exe_name);
    fs::write(&exe_path, format!("#!/bin/sh\n{}", unit.script_body)).unwrap();
    platform::make_executable(&exe_path).unwrap();

    let mut assets = Vec::new();
    if let Some(skill) = unit.skill_text {
        let skill_dir = dir.join("skills").join("aigit");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), skill).unwrap();
        assets.push("skills");
    }

    let reqs: BTreeMap<&str, &str> = unit.requires.iter().copied().collect();
    let manifest = json!({
        "schema": 2,
        "id": unit.id,
        "version": unit.version,
        "build": {"target": unit.target, "commit": "12345678", "dirty": false},
        "entrypoints": [{"name": bin_name, "path": format!("bin/{exe_name}")}],
        "requires": reqs,
        "daemon": unit.daemon,
        "assets": assets,
        "interfaces": {"kernel_request": 2},
        "capabilities": {
            "commands": if unit.id == "core" { vec![] } else { vec![unit.id] },
            "points": unit.points,
        },
    });
    fs::write(
        dir.join("plugin.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    tree_sha256(dir)
}

fn pack_tar_gz(src_dir: &Path, archive_path: &Path) {
    let top_name = src_dir.file_name().unwrap();
    let file = File::create(archive_path).unwrap();
    let enc = GzEncoder::new(file, Compression::fast());
    let mut tar = tar::Builder::new(enc);
    tar.append_dir_all(top_name, src_dir).unwrap();
    tar.finish().unwrap();
    let enc = tar.into_inner().unwrap();
    enc.finish().unwrap();

    let data = fs::read(archive_path).unwrap();
    let sha = hex_lower(&Sha256::digest(&data));
    let mut sha_path = archive_path.as_os_str().to_os_string();
    sha_path.push(".sha256");
    fs::write(
        PathBuf::from(sha_path),
        format!(
            "{sha}  {}\n",
            archive_path.file_name().unwrap().to_string_lossy()
        ),
    )
    .unwrap();
}

fn build_bundle(
    parent: &Path,
    name: &str,
    version: &str,
    core: &UnitDef<'_>,
    plugins: &[UnitDef<'_>],
    default_set: &[&str],
) -> PathBuf {
    let stage = parent.join(name);
    fs::create_dir_all(stage.join("plugins")).unwrap();
    let core_sha = write_unit_dir(&stage.join("core"), core);

    let mut plugin_entries = serde_json::Map::new();
    for p in plugins {
        let p_sha = write_unit_dir(&stage.join("plugins").join(p.id), p);
        let reqs: BTreeMap<&str, &str> = p.requires.iter().copied().collect();
        plugin_entries.insert(
            p.id.to_string(),
            json!({
                "version": p.version,
                "requires": reqs,
                "daemon": p.daemon,
                "path": format!("plugins/{}/", p.id),
                "sha256": p_sha,
            }),
        );
    }

    let release = json!({
        "schema": 1,
        "version": version,
        "target": TARGET,
        "commit": "12345678",
        "dirty": false,
        "core": {"version": core.version, "path": "core/", "sha256": core_sha},
        "plugins": plugin_entries,
        "sets": {
            "default": default_set,
        },
    });
    fs::write(
        stage.join("release.json"),
        serde_json::to_vec_pretty(&release).unwrap(),
    )
    .unwrap();

    let archive = parent.join(format!("{name}.tar.gz"));
    pack_tar_gz(&stage, &archive);
    archive
}

fn build_single(parent: &Path, name: &str, unit: &UnitDef<'_>) -> PathBuf {
    let dir = parent.join(name);
    write_unit_dir(&dir, unit);
    let archive = parent.join(format!("{name}.tar.gz"));
    pack_tar_gz(&dir, &archive);
    archive
}

fn run_aigit(
    home: &Path,
    cwd: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> (bool, Value, String) {
    let mut cmd = Command::new(aigit_bin());
    cmd.current_dir(cwd)
        .args(args)
        .env("AIGIT_INSTALL_ROOT", home.join(".local/aigit"))
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
        .env("AIGIT_SKILLS_DIR", home.join("skills-out"));
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let parsed = serde_json::from_str::<Value>(stdout.trim()).unwrap_or(Value::Null);
    (out.status.success(), parsed, format!("{stdout}{stderr}"))
}

fn init_git_repo(home: &Path, dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "tester"],
        &["config", "user.email", "tester@example.invalid"],
        &["config", "aigit.follow", "false"],
        &["commit", "--allow-empty", "-q", "-m", "init"],
    ] {
        let out = Command::new("git")
            .current_dir(dir)
            .env("AIGIT_INSTALL_ROOT", home.join(".local/aigit"))
            .env("HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn version_script(id: &str, version: &str) -> String {
    format!("echo \"{id} {version}\"\n")
}

#[test]
fn dev_dry_run_reads_real_workspace_and_includes_assets_and_dependencies() {
    let tmp = TempDir::new().unwrap();
    let source = aigit_test_kit::manifest_dir();
    let install = tmp.path().join("isolated");
    let (ok, plan, raw) = run_aigit(
        tmp.path(),
        source,
        &["plugins", "dev", "--dry-run", "--json"],
        &[("AIGIT_INSTALL_ROOT", install.to_str().unwrap())],
    );
    assert!(ok && plan["dry_run"] == true, "{raw}");
    let units = plan["applied"].as_array().unwrap();
    let ids: Vec<_> = units.iter().map(|v| v["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"agent") && ids.contains(&"core"));
    let pos = |id| ids.iter().position(|v| *v == id).unwrap();
    assert!(pos("card") < pos("web"));
    assert_eq!(units[pos("web")]["daemon"], true);
    assert!(
        plan["skills"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "aigit")
    );
    let version = semver::Version::parse(plan["version"].as_str().unwrap()).unwrap();
    assert!(version.pre.as_str().starts_with("dev."));
    assert_eq!(version.build.len(), 8);
    assert!(!install.exists());
}

#[test]
fn dev_rebuilds_at_one_commit_can_roll_back_to_the_previous_binary() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("src");
    init_git_repo(tmp.path(), &repo);
    fs::create_dir_all(repo.join("release/plugins")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("Cargo.toml"),
        r#"
[workspace]
[workspace.package]
version = "0.4.0"
[package]
name = "aigit-demo"
version.workspace = true
edition = "2021"
"#,
    )
    .unwrap();
    fs::write(
        repo.join("release/plugins/demo.json"),
        r#"{"schema":1,"id":"demo","entrypoints":["aigit-demo"]}"#,
    )
    .unwrap();
    let source = repo.join("src/main.rs");
    let build = |message: &str| {
        fs::write(
            &source,
            format!(r#"fn main() {{ println!("{message}"); }}"#),
        )
        .unwrap();
        let target = tmp.path().join("target");
        let (ok, report, raw) = run_aigit(
            tmp.path(),
            &repo,
            &["plugins", "dev", "demo", "--no-repos", "--json"],
            &[("CARGO_TARGET_DIR", target.to_str().unwrap())],
        );
        assert!(ok, "{raw}");
        report["version"].clone()
    };
    let first = build("first");
    let second = build("second");
    assert_ne!(first, second);
    assert_eq!(second, build("second"));
    let (ok, _, raw) = run_aigit(
        tmp.path(),
        &repo,
        &["plugins", "rollback", "demo", "--no-repos", "--json"],
        &[],
    );
    assert!(ok, "{raw}");
    let output = Command::new(
        tmp.path()
            .join(".local/aigit/bin")
            .join(format!("aigit-demo{}", std::env::consts::EXE_SUFFIX)),
    )
    .output()
    .unwrap();
    assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), "first");
}

#[test]
fn bundle_apply_deps_version_constraints_and_remove_cascade() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let pkgs = tmp.path().join("pkgs");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&pkgs).unwrap();

    let core = UnitDef {
        id: "core",
        version: "0.4.1",
        target: TARGET,
        requires: vec![],
        daemon: false,
        points: vec![],
        script_body: version_script("core", "0.4.1"),
        skill_text: Some("# aigit skill v1\n"),
    };
    let card = UnitDef {
        id: "card",
        version: "0.4.1",
        target: TARGET,
        requires: vec![],
        daemon: false,
        points: vec!["status"],
        script_body: version_script("card", "0.4.1"),
        skill_text: None,
    };
    let web = UnitDef {
        id: "web",
        version: "0.4.1",
        target: TARGET,
        requires: vec![("card", "^0.4.0")],
        daemon: true,
        points: vec!["status"],
        script_body: version_script("web", "0.4.1"),
        skill_text: None,
    };
    let bundle = build_bundle(
        &pkgs,
        "bundle-0.4.1",
        "0.4.1",
        &core,
        &[card, web],
        &["card", "web"],
    );

    // 已存在的自建入口不能被覆盖，失败后前面的 card 也须撤销。
    let stable = home.join(".local/aigit/bin");
    fs::create_dir_all(&stable).unwrap();
    let web_entry = stable.join("aigit-web");
    fs::write(&web_entry, "custom").unwrap();
    let (ok, _, _) = run_aigit(
        &home,
        &work,
        &[
            "plugins",
            "apply",
            "--from",
            bundle.to_str().unwrap(),
            "--only",
            "web",
            "--json",
        ],
        &[],
    );
    assert!(!ok);
    assert_eq!(fs::read_to_string(&web_entry).unwrap(), "custom");
    assert!(!stable.join("aigit-card").is_symlink());
    fs::remove_file(web_entry).unwrap();

    // 1. 只请求 --only web：自动按拓扑序拉齐 card -> web。
    let (ok, val, raw) = run_aigit(
        &home,
        &work,
        &[
            "plugins",
            "apply",
            "--from",
            bundle.to_str().unwrap(),
            "--only",
            "web",
            "--json",
        ],
        &[],
    );
    assert!(ok, "apply --only web failed: {raw}");
    let ids: Vec<&str> = val["applied"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["card", "web"]);

    // 2. check 通过，且外部命令 `aigit web` 直接通过底座 bin/ 找到（无需改 PATH）。
    let (ok, check_val, raw) = run_aigit(&home, &work, &["plugins", "check", "--json"], &[]);
    assert!(ok && check_val["ok"] == true, "check failed: {raw}");
    let out = Command::new(aigit_bin())
        .current_dir(&work)
        .env("AIGIT_INSTALL_ROOT", home.join(".local/aigit"))
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin")
        .args(["web", "--version"])
        .output()
        .unwrap();
    assert!(out.status.success(), "external lookup failed: {:?}", out);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "web 0.4.1");

    // 级联卸载中途失败时恢复已经移走的 web 和入口。
    let (ok, _, _) = run_aigit(
        &home,
        &work,
        &["plugins", "remove", "card", "--cascade", "--json"],
        &[("AIGIT_PKG_FAIL_SWITCH", "card")],
    );
    assert!(!ok);
    assert!(stable.join("aigit-web").is_file());
    let (ok, val, _) = run_aigit(&home, &work, &["plugins", "check", "--json"], &[]);
    assert!(ok && val["units"].as_array().unwrap().len() == 2);

    // 3. 单独升级 card 到不兼容的 0.5.0：被已装 web (^0.4.0) 拦截。
    let card_050 = build_single(
        &pkgs,
        "card-0.5.0",
        &UnitDef {
            id: "card",
            version: "0.5.0",
            target: TARGET,
            requires: vec![],
            daemon: false,
            points: vec!["status"],
            script_body: version_script("card", "0.5.0"),
            skill_text: None,
        },
    );
    let (ok, err_val, _) = run_aigit(
        &home,
        &work,
        &[
            "plugins",
            "install",
            "--from",
            card_050.to_str().unwrap(),
            "--json",
        ],
        &[],
    );
    assert!(!ok);
    assert_eq!(err_val["error"], "dependency_conflict");

    // 4. `-dev` 版本：0.4.2-dev.15+abcdef12 满足 ^0.4.0，0.5.0-dev.1+abcdef12 被拦截。
    let card_dev_ok = build_single(
        &pkgs,
        "card-dev-ok",
        &UnitDef {
            id: "card",
            version: "0.4.2-dev.15+abcdef12",
            target: TARGET,
            requires: vec![],
            daemon: false,
            points: vec!["status"],
            script_body: version_script("card", "0.4.2-dev.15"),
            skill_text: None,
        },
    );
    let (ok, _, raw) = run_aigit(
        &home,
        &work,
        &[
            "plugins",
            "install",
            "--from",
            card_dev_ok.to_str().unwrap(),
            "--json",
        ],
        &[],
    );
    assert!(ok, "dev 0.4.2-dev.15 should satisfy ^0.4.0: {raw}");

    let card_dev_bad = build_single(
        &pkgs,
        "card-dev-bad",
        &UnitDef {
            id: "card",
            version: "0.5.0-dev.1+abcdef12",
            target: TARGET,
            requires: vec![],
            daemon: false,
            points: vec!["status"],
            script_body: version_script("card", "0.5.0-dev.1"),
            skill_text: None,
        },
    );
    let (ok, err_val, _) = run_aigit(
        &home,
        &work,
        &[
            "plugins",
            "install",
            "--from",
            card_dev_bad.to_str().unwrap(),
            "--json",
        ],
        &[],
    );
    assert!(!ok);
    assert_eq!(err_val["error"], "dependency_conflict");

    // 5. 卸载 card 被 web 拦住；--cascade 逆拓扑卸载 web -> card。
    let (ok, err_val, _) = run_aigit(&home, &work, &["plugins", "remove", "card", "--json"], &[]);
    assert!(!ok);
    assert_eq!(err_val["error"], "dependency_conflict");

    let (ok, rem_val, raw) = run_aigit(
        &home,
        &work,
        &["plugins", "remove", "card", "--cascade", "--json"],
        &[],
    );
    assert!(ok, "cascade remove failed: {raw}");
    assert_eq!(rem_val["removed"], json!(["web", "card"]));

    // 6. 错 SHA256、错平台、循环依赖均拒绝且无残留。
    let mut sha_file = card_050.as_os_str().to_os_string();
    sha_file.push(".sha256");
    fs::write(PathBuf::from(sha_file), "0000000000000000  bad.tar.gz\n").unwrap();
    let (ok, err_val, _) = run_aigit(
        &home,
        &work,
        &[
            "plugins",
            "install",
            "--from",
            card_050.to_str().unwrap(),
            "--json",
        ],
        &[],
    );
    assert!(!ok && err_val["error"] == "checksum", "{err_val}");

    let wrong_target = build_single(
        &pkgs,
        "wrong-target",
        &UnitDef {
            id: "card",
            version: "0.4.1",
            target: "sparc64-unknown-none",
            requires: vec![],
            daemon: false,
            points: vec![],
            script_body: version_script("card", "0.4.1"),
            skill_text: None,
        },
    );
    let (ok, err_val, _) = run_aigit(
        &home,
        &work,
        &[
            "plugins",
            "install",
            "--from",
            wrong_target.to_str().unwrap(),
            "--json",
        ],
        &[],
    );
    assert!(!ok && err_val["error"] == "target", "{err_val}");

    let cycle_bundle = build_bundle(
        &pkgs,
        "cycle-0.4.1",
        "0.4.1",
        &core,
        &[
            UnitDef {
                id: "alpha",
                version: "0.4.1",
                target: TARGET,
                requires: vec![("beta", "^0.4.0")],
                daemon: false,
                points: vec![],
                script_body: version_script("alpha", "0.4.1"),
                skill_text: None,
            },
            UnitDef {
                id: "beta",
                version: "0.4.1",
                target: TARGET,
                requires: vec![("alpha", "^0.4.0")],
                daemon: false,
                points: vec![],
                script_body: version_script("beta", "0.4.1"),
                skill_text: None,
            },
        ],
        &["alpha", "beta"],
    );
    let (ok, err_val, _) = run_aigit(
        &home,
        &work,
        &[
            "plugins",
            "apply",
            "--from",
            cycle_bundle.to_str().unwrap(),
            "--json",
        ],
        &[],
    );
    assert!(!ok && err_val["error"] == "dependency_cycle", "{err_val}");
}

#[path = "pkg_base/switch.rs"]
mod switch;
#[path = "pkg_base/transactions.rs"]
mod transactions;
