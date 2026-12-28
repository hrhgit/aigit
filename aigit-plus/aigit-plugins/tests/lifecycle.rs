use aigit_plugin_kit::testing::build_bin;
use flate2::{Compression, write::GzEncoder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const TARGET: &str = env!("AIGIT_PLUGIN_TARGET");
const SUFFIX: &str = std::env::consts::EXE_SUFFIX;

struct Lab {
    _temp: tempfile::TempDir,
    install: PathBuf,
    releases: PathBuf,
    repo: PathBuf,
}

impl Lab {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let prefix = temp.path().join("install");
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let status = Command::new("git")
            .current_dir(&repo)
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(status.success());
        Self {
            install: prefix,
            releases: temp.path().join("releases"),
            repo,
            _temp: temp,
        }
    }

    fn command(&self, args: &[&str]) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_aigit-plugins"))
            .env("AIGIT_INSTALL_ROOT", &self.install)
            .env("AIGIT_RELEASE_DIR", &self.releases)
            .current_dir(&self.repo)
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
            panic!(
                "{e}: args={args:?}, stderr={}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
        assert_eq!(value["ok"], output.status.success(), "{value}");
        value
    }

    fn set_registered(&self, path: &Path) {
        let status = Command::new("git")
            .current_dir(&self.repo)
            .args([
                "config",
                "--local",
                "aigit.disk.registered",
                path.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn registered(&self) -> String {
        let output = Command::new("git")
            .current_dir(&self.repo)
            .args(["config", "--local", "--get", "aigit.disk.registered"])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn release(&self, version: &str, target: &str) -> PathBuf {
        self.archive(version, target, cfg!(windows))
    }

    fn archive(&self, version: &str, target: &str, zipped: bool) -> PathBuf {
        self.archive_bytes(version, target, zipped, version.as_bytes())
    }

    fn archive_bytes(
        &self,
        version: &str,
        target: &str,
        zipped: bool,
        executable: &[u8],
    ) -> PathBuf {
        let relative = format!("bin/aigit-disk{SUFFIX}");
        let manifest = json!({
            "schema": 1,
            "id": "disk",
            "version": version,
            "build": {"target": target},
            "entrypoints": [{"name": "aigit-disk", "path": relative}],
        });
        let files = vec![
            ("plugin.json".to_string(), manifest.to_string().into_bytes()),
            (relative, executable.to_vec()),
        ];
        self.archive_files("disk", version, zipped, files)
    }

    fn archive_files(
        &self,
        id: &str,
        version: &str,
        zipped: bool,
        files: Vec<(String, Vec<u8>)>,
    ) -> PathBuf {
        let directory = self.releases.join("plugins").join(id).join(version);
        fs::create_dir_all(&directory).unwrap();
        let root = format!("aigit-{id}-{version}-{TARGET}");
        let path = if zipped {
            let path = directory.join(format!("{root}.zip"));
            let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
            for (name, data) in files {
                zip.start_file(
                    format!("{root}/{name}"),
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated),
                )
                .unwrap();
                zip.write_all(&data).unwrap();
            }
            zip.finish().unwrap();
            path
        } else {
            let path = directory.join(format!("{root}.tar.gz"));
            let gzip = GzEncoder::new(File::create(&path).unwrap(), Compression::fast());
            let mut archive = tar::Builder::new(gzip);
            for (name, data) in files {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                archive
                    .append_data(&mut header, format!("{root}/{name}"), data.as_slice())
                    .unwrap();
            }
            archive.into_inner().unwrap().finish().unwrap();
            path
        };
        write_checksum(&path);
        path
    }
}

#[test]
fn real_package_refreshes_enabled_repo_after_update_and_rollback() {
    let lab = Lab::new();
    let manager = Path::new(env!("CARGO_BIN_EXE_aigit-plugins"));
    let disk = build_bin(manager, "aigit-disk", "aigit-disk");
    let executable = fs::read(disk).unwrap();
    let v1 = lab.archive_bytes("0.3.0", TARGET, cfg!(windows), &executable);
    lab.command(&["install", "disk", "--from", v1.to_str().unwrap()]);
    let old = lab
        .install
        .join(format!("plugins/disk/0.3.0/bin/aigit-disk{SUFFIX}"));
    lab.set_registered(&old);

    lab.archive_bytes("0.3.1", TARGET, cfg!(windows), &executable);
    let updated = lab.command(&["update", "disk"]);
    assert_eq!(updated["plugin"]["version"], "0.3.1", "{updated}");
    assert_eq!(updated["registration"]["changed"], true, "{updated}");
    let stable = lab
        .install
        .join(format!("plugins/disk/current/bin/aigit-disk{SUFFIX}"))
        .canonicalize()
        .unwrap();
    assert_eq!(
        Path::new(updated["registration"]["path"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        stable
    );
    assert_eq!(Path::new(&lab.registered()).canonicalize().unwrap(), stable);

    let output = Command::new(&stable)
        .current_dir(&lab.repo)
        .args(["--version", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let version: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(version["name"], "aigit-disk");

    let rolled_back = lab.command(&["rollback", "disk"]);
    assert_eq!(rolled_back["plugin"]["version"], "0.3.0", "{rolled_back}");
    assert_eq!(
        rolled_back["registration"]["changed"], false,
        "{rolled_back}"
    );
    assert_eq!(Path::new(&lab.registered()).canonicalize().unwrap(), stable);
}

#[test]
fn agent_package_keeps_adapter_registration_usable_across_version_switches() {
    let lab = Lab::new();
    let manager = Path::new(env!("CARGO_BIN_EXE_aigit-plugins"));
    let fake_host_dir = lab._temp.path().join("host-bin");
    fs::create_dir(&fake_host_dir).unwrap();
    let fake_claude = fake_host_dir.join(format!("claude{SUFFIX}"));
    // A program that exits on unknown arguments keeps Claude probing local to the fixture.
    aigit_plugin_kit::testing::copy_bin(manager, &fake_claude);
    let path = std::env::join_paths(std::iter::once(fake_host_dir).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let adapter = build_bin(manager, "aigit-host-claude", "aigit-agent-claude");
    let host_resource = include_bytes!("../../aigit-agent/hosts/claude/.claude-plugin/plugin.json");
    let entrypoints = [
        ("aigit-agent", b"unused main entrypoint".to_vec()),
        ("aigit-agent-claude", fs::read(adapter).unwrap()),
    ];
    for version in ["0.3.0", "0.3.1"] {
        let manifest = json!({
            "schema": 1,
            "id": "agent",
            "version": version,
            "build": {"target": TARGET},
            "interfaces": {"kernel_request": 2, "host_wire": 1},
            "entrypoints": entrypoints.iter().map(|(name, _)| {
                json!({"name": name, "path": format!("bin/{name}{SUFFIX}")})
            }).collect::<Vec<_>>(),
            "assets": ["hosts"],
        });
        let mut files = vec![
            ("plugin.json".into(), manifest.to_string().into_bytes()),
            (
                "hosts/claude/.claude-plugin/plugin.json".into(),
                host_resource.to_vec(),
            ),
        ];
        files.extend(
            entrypoints
                .iter()
                .map(|(name, bytes)| (format!("bin/{name}{SUFFIX}"), bytes.clone())),
        );
        lab.archive_files("agent", version, cfg!(windows), files);
    }
    let launcher = lab.install.join(format!(
        "plugins/agent/current/bin/aigit-agent-claude{SUFFIX}"
    ));
    let calls: [&[&str]; 3] = [
        &["install", "agent", "--version", "0.3.0"],
        &["update", "agent"],
        &["rollback", "agent"],
    ];
    for (args, version) in calls.into_iter().zip(["0.3.0", "0.3.1", "0.3.0"]) {
        let changed = lab.command(args);
        assert_eq!(changed["plugin"]["version"], version, "{changed}");
        assert!(
            lab.install
                .join(format!(
                    "plugins/agent/{version}/hosts/claude/.claude-plugin/plugin.json"
                ))
                .is_file()
        );

        let mut adapter = Command::new(&launcher)
            .args(["setup"])
            .current_dir(&lab.repo)
            .env("PATH", &path)
            .env("CLAUDE_CONFIG_DIR", lab._temp.path().join("claude-config"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let request = json!({
            "version": 1,
            "id": "claude",
            "program": launcher,
            "op": "plan",
            "scope": "project",
            "dirs": [],
        });
        writeln!(adapter.stdin.take().unwrap(), "{request}").unwrap();
        let out = adapter.wait_with_output().unwrap();
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(out.status.success(), "{result}");
        assert_eq!(result["ok"], true, "{result}");
    }
    assert_eq!(lab.command(&["remove", "agent"])["ok"], true);
    assert!(!launcher.exists());
}

#[test]
fn independent_dsh_setup_finds_assets_through_stable_entrypoints() {
    let lab = Lab::new();
    let manager = Path::new(env!("CARGO_BIN_EXE_aigit-plugins"));
    let fake_host_dir = lab._temp.path().join("host-bin");
    fs::create_dir(&fake_host_dir).unwrap();
    // Planning checks that dsh is on PATH but does not run it.
    aigit_plugin_kit::testing::copy_bin(manager, &fake_host_dir.join(format!("dsh{SUFFIX}")));
    let path = std::env::join_paths(std::iter::once(fake_host_dir).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let entrypoints = [
        ("aigit-agent", "aigit-agent"),
        ("aigit-host-dsh", "aigit-agent-dsh"),
    ];
    let manifest = json!({
        "schema": 1,
        "id": "agent",
        "version": "0.3.0",
        "build": {"target": TARGET},
        "entrypoints": entrypoints.map(|(_, name)| {
            json!({"name": name, "path": format!("bin/{name}{SUFFIX}")})
        }),
        "assets": ["hosts"],
    });
    let mut files = vec![("plugin.json".into(), manifest.to_string().into_bytes())];
    for (package, name) in entrypoints {
        let bin = build_bin(manager, package, name);
        files.push((format!("bin/{name}{SUFFIX}"), fs::read(bin).unwrap()));
    }
    let resources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../aigit-agent/hosts/dsh");
    for rel in [
        "package.json",
        "cordis.patch.yml",
        "lib/index.js",
        "lib/spawn.js",
        "lib/payload.js",
        "lib/subagents.js",
        "lib/types.js",
        "lib/wake.js",
    ] {
        files.push((
            format!("hosts/dsh/{rel}"),
            fs::read(resources.join(rel)).unwrap(),
        ));
    }
    let archive = lab.archive_files("agent", "0.3.0", cfg!(windows), files);
    let installed = lab.command(&["install", "agent", "--from", archive.to_str().unwrap()]);
    assert_eq!(installed["ok"], true, "{installed}");

    let current = lab.install.join("plugins/agent/current");
    let agent = current.join(format!("bin/aigit-agent{SUFFIX}"));
    let dsh = current.join(format!("bin/aigit-agent-dsh{SUFFIX}"));
    let home = lab._temp.path().join("dsh-home");
    let request = json!({
        "version": 1,
        "op": "plan",
        "scope": "global",
        "dirs": [],
        "hosts": ["dsh"],
        "candidates": {"dsh": dsh},
    });
    let mut child = Command::new(agent)
        .args(["host", "setup"])
        .current_dir(&lab.repo)
        .env("PATH", path)
        .env("DSH_HOME", &home)
        .env_remove("AIGIT_AGENT_DSH_PACKAGE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    let output = child.wait_with_output().unwrap();
    let plan: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(output.status.success(), "{plan}");
    assert_eq!(plan["ok"], true, "{plan}");
    assert_eq!(plan["hosts"][0]["id"], "dsh", "{plan}");
    assert_eq!(plan["hosts"][0]["scopes"], json!(["global"]), "{plan}");
    assert!(!home.exists(), "planning wrote to {}", home.display());
}

fn sha_file(path: &Path) -> PathBuf {
    path.with_file_name(format!(
        "{}.sha256",
        path.file_name().unwrap().to_str().unwrap()
    ))
}

fn write_checksum(path: &Path) {
    let digest = Sha256::digest(fs::read(path).unwrap());
    let digest = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    fs::write(
        sha_file(path),
        format!("{digest}  {}\n", path.file_name().unwrap().display()),
    )
    .unwrap();
}

#[test]
fn installs_deflated_zip_with_package_relative_entrypoints() {
    let lab = Lab::new();
    let archive = lab.archive("0.3.0", TARGET, true);
    let installed = lab.command(&["install", "disk", "--from", archive.to_str().unwrap()]);
    let root = PathBuf::from(installed["plugin"]["path"].as_str().unwrap());
    assert_eq!(
        fs::read(root.join(format!("bin/aigit-disk{SUFFIX}"))).unwrap(),
        b"0.3.0"
    );
    assert!(
        lab.install
            .join(format!("plugins/disk/current/bin/aigit-disk{SUFFIX}"))
            .is_file()
    );
    assert_eq!(lab.command(&["remove", "disk"])["changed"], true);
    assert!(!lab.install.join("plugins/disk/current").exists());
}

#[test]
fn installs_updates_rolls_back_and_removes_only_the_independent_package() {
    let lab = Lab::new();
    let aggregate = lab.install.join(format!("current/bin/aigit-disk{SUFFIX}"));
    fs::create_dir_all(aggregate.parent().unwrap()).unwrap();
    fs::write(&aggregate, b"aggregate").unwrap();
    let v1 = lab.release("0.3.0", TARGET);
    assert_eq!(lab.command(&["list"])["plugins"], json!([]));
    let response = lab.command(&["install", "disk", "--from", v1.to_str().unwrap()]);
    assert_eq!(response["plugin"]["version"], "0.3.0", "{response}");
    assert_eq!(response["changed"], true);
    assert!(
        lab.install
            .join(format!("plugins/disk/current/bin/aigit-disk{SUFFIX}"))
            .is_file()
    );
    assert_eq!(
        lab.command(&["install", "disk", "--version", "0.3.0"])["changed"],
        false
    );

    lab.release("0.3.1", TARGET);
    lab.release("0.3.10", TARGET);
    let response = lab.command(&["update", "disk"]);
    assert_eq!(response["plugin"]["version"], "0.3.10", "{response}");
    assert_eq!(lab.command(&["list"])["plugins"][0]["version"], "0.3.10");
    assert!(
        lab.install
            .join(format!("plugins/disk/current/bin/aigit-disk{SUFFIX}"))
            .is_file()
    );
    assert_eq!(
        lab.command(&["rollback", "disk"])["plugin"]["version"],
        "0.3.0"
    );
    assert!(
        lab.install
            .join(format!("plugins/disk/current/bin/aigit-disk{SUFFIX}"))
            .is_file()
    );
    assert_eq!(lab.command(&["rollback", "disk"])["error"], "no_previous");
    assert_eq!(lab.command(&["remove", "disk"])["changed"], true);
    assert_eq!(lab.command(&["list"])["plugins"], json!([]));
    assert!(!lab.install.join("plugins/disk").exists());
    assert_eq!(lab.command(&["remove", "disk"])["changed"], false);
    assert_eq!(fs::read(aggregate).unwrap(), b"aggregate");
}

#[test]
fn refreshes_enabled_repo_registration_after_update_and_rollback() {
    let lab = Lab::new();
    let v1 = lab.release("0.3.0", TARGET);
    lab.command(&["install", "disk", "--from", v1.to_str().unwrap()]);
    let old = lab
        .install
        .join(format!("plugins/disk/0.3.0/bin/aigit-disk{SUFFIX}"));
    lab.set_registered(&old);

    lab.release("0.3.1", TARGET);
    let updated = lab.command(&["update", "disk"]);
    assert_eq!(updated["plugin"]["version"], "0.3.1", "{updated}");
    assert_eq!(updated["registration"]["changed"], true, "{updated}");
    let stable = lab
        .install
        .join(format!("plugins/disk/current/bin/aigit-disk{SUFFIX}"));
    let stable = stable.canonicalize().unwrap();
    assert_eq!(updated["registration"]["path"], stable.to_str().unwrap());
    assert_eq!(Path::new(&lab.registered()).canonicalize().unwrap(), stable);

    let rolled_back = lab.command(&["rollback", "disk"]);
    assert_eq!(rolled_back["plugin"]["version"], "0.3.0", "{rolled_back}");
    assert_eq!(
        rolled_back["registration"]["changed"], false,
        "{rolled_back}"
    );
    assert_eq!(Path::new(&lab.registered()).canonicalize().unwrap(), stable);
}

#[test]
fn failed_update_preserves_active_version_and_remove_preserves_modified_files() {
    let lab = Lab::new();
    lab.release("0.3.0", TARGET);
    let installed = lab.command(&["install", "disk"]);
    let path = PathBuf::from(installed["plugin"]["path"].as_str().unwrap());
    let bad = lab.release("0.3.1", "some-other-target");
    assert_eq!(lab.command(&["update", "disk"])["error"], "target");
    fs::write(sha_file(&bad), b"wrong-digest").unwrap();
    assert_eq!(lab.command(&["update", "disk"])["error"], "checksum");
    assert_eq!(lab.command(&["list"])["plugins"][0]["version"], "0.3.0");
    assert!(!lab.install.join("plugins/disk/0.3.1").exists());

    let manual = path.join("user.txt");
    fs::write(&manual, b"keep this").unwrap();
    assert_eq!(lab.command(&["remove", "disk"])["error"], "modified");
    assert_eq!(fs::read(&manual).unwrap(), b"keep this");
    assert_eq!(lab.command(&["list"])["plugins"][0]["version"], "0.3.0");
}
