//! The native failure reply covers every failing package and its local dependencies.
use crate::common::{Scene, base};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::{Command, Output};

const HINT: &str = "不是你改出来的，主干检查会处理";
const BROKEN: &str = "pub fn value() -> u32 { false }\n";
const GOOD: &str = "pub fn value() -> u32 { 1 }\n";

fn cargo(scene: &Scene, dir: &str, args: &[&str]) -> Output {
    let mut cmd = Command::new("cargo");
    scene.env(&mut cmd);
    cmd.current_dir(scene.dir(dir)).args(args).output().unwrap()
}

fn workspace(host: &str) -> Scene {
    let scene = Scene::new("compiler-hint", &["seed", "a"]);
    scene.config("aigit.follow", "false");
    scene.write("seed", ".gitignore", "target/\n.cargo/config\n");
    scene.write(
        "seed",
        "Cargo.toml",
        "[workspace]\nmembers = ['app', 'peer', 'bridge', 'leaf', 'other']\nresolver = '2'\n\
         [workspace.dependencies]\nbridge = { path = 'bridge' }\n",
    );
    for (name, deps, code) in [
        ("app", "[dependencies]\nbridge.workspace = true\n", BROKEN),
        ("peer", "", BROKEN),
        (
            "bridge",
            "[dependencies]\nleaf = { path = '../leaf' }\n",
            GOOD,
        ),
        ("leaf", "", GOOD),
        ("other", "", GOOD),
    ] {
        let build = if name == "other" {
            "build = 'setup.rs'\n"
        } else {
            ""
        };
        scene.write(
            "seed",
            &format!("{name}/Cargo.toml"),
            &format!(
                "[package]\nname = '{name}'\nversion = '0.1.0'\nedition = '2021'\n{build}{deps}"
            ),
        );
        scene.write("seed", &format!("{name}/src/lib.rs"), code);
    }
    scene.write("seed", "other/setup.rs", "fn main() {}\n");
    let output = cargo(&scene, "seed", &["generate-lockfile", "--offline"]);
    assert!(output.status.success(), "{output:?}");
    scene.aigit(&scene.dir("seed"), &["land"]);
    scene.settle();
    scene.aigit(&scene.dir("a"), &["sync"]);
    let mut start = base(&scene.dir("a"), "a", "SessionStart");
    start["source"] = json!("startup");
    scene.host_reply(host, &start);
    scene
}

fn fail(scene: &Scene, target: &[&str], expected_packages: &[&str]) -> String {
    fail_host(scene, "claude", target, expected_packages)
}

fn fail_host(scene: &Scene, host: &str, target: &[&str], expected_packages: &[&str]) -> String {
    let mut args = vec!["check", "--offline", "--locked", "--message-format=json"];
    args.extend(target);
    let command = format!("cargo {}", args.join(" "));
    let mut pre = base(&scene.dir("a"), "a", "PreToolUse");
    pre["tool_name"] = json!("Bash");
    pre["tool_use_id"] = json!("check");
    pre["tool_input"] = json!({"command": command});
    scene.host_reply(host, &pre);
    let output = cargo(scene, "a", &args);
    assert!(!output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let packages: BTreeSet<_> = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|item| item["reason"] == "compiler-message" && item["message"]["level"] == "error")
        .map(|item| item["target"]["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        packages,
        expected_packages.iter().map(|p| (*p).into()).collect()
    );
    let mut post = pre;
    post["hook_event_name"] = json!(if host == "codex" {
        "PostToolUse"
    } else {
        "PostToolUseFailure"
    });
    post["tool_response"] = json!({"stdout": stdout, "exit_code": output.status.code()});
    post["error"] = json!("command failed");
    Scene::said(&scene.host_reply(host, &post))
}

fn cache_file(scene: &Scene) -> PathBuf {
    let git_dir = scene.git(&scene.dir("a"), &["rev-parse", "--absolute-git-dir"]);
    PathBuf::from(git_dir).join("aigit-agent-cargo-graph.json")
}

#[test]
fn uncommitted_transitive_dependency_prevents_hint() {
    let scene = workspace("claude");
    scene.edit("a", "a", "other/src/lib.rs", "pub fn unrelated() {}\n");
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(reply.contains(HINT), "{reply}");
    assert!(scene.state("a")["landing"]["check_failed"].is_array());
    scene.write("a", "leaf/src/lib.rs", "pub fn value() -> u32 { 2 }\n");
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(!reply.contains(HINT), "{reply}");
    // The next command starts with that edit already recorded, but still
    // uncommitted. The dependency closure must itself suppress the hint.
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(!reply.contains(HINT), "{reply}");
}

#[test]
fn changed_build_configuration_prevents_hint() {
    let scene = workspace("claude");
    scene.edit("a", "a", "other/src/lib.rs", "pub fn unrelated() {}\n");
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(reply.contains(HINT), "{reply}");
    scene.edit(
        "a",
        "a",
        ".cargo/config.toml",
        "[build]\nrustflags = ['-g']\n",
    );
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(!reply.contains(HINT), "{reply}");
    std::fs::remove_file(scene.dir("a").join(".cargo/config.toml")).unwrap();
    fail(&scene, &["-p", "app"], &["app"]);
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(reply.contains(HINT), "{reply}");
    scene.write("a", ".cargo/config", "[build]\nrustflags = ['-g']\n");
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(!reply.contains(HINT), "{reply}");
    std::fs::remove_file(scene.dir("a").join(".cargo/config")).unwrap();
    scene.edit(
        "a",
        "a",
        "other/setup.rs",
        "fn main() { println!(\"cargo:rerun-if-changed=setup.rs\"); }\n",
    );
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(!reply.contains(HINT), "{reply}");
}

#[test]
fn every_failing_package_must_be_disjoint() {
    let scene = workspace("codex");
    let flags = ["--workspace", "--keep-going", "-j2"];
    let reply = fail_host(&scene, "codex", &flags, &["app", "peer"]);
    assert_eq!(reply.matches(HINT).count(), 1, "{reply}");
    scene.write("a", "peer/README", "changed here\n");
    let mut edit = base(&scene.dir("a"), "a", "PostToolUse");
    edit["tool_name"] = json!("apply_patch");
    edit["tool_input"] = json!({"input": "*** Begin Patch\n*** Add File: peer/README\n+changed here\n*** End Patch"});
    scene.host_reply("codex", &edit);
    let reply = fail_host(&scene, "codex", &flags, &["app", "peer"]);
    assert!(!reply.contains(HINT), "{reply}");
}

#[test]
fn own_landed_dependency_change_prevents_hint() {
    let scene = workspace("claude");
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(reply.contains(HINT), "{reply}");
    scene.write("a", "other/src/lib.rs", "pub fn unrelated() {}\n");
    scene.aigit(&scene.dir("a"), &["land"]);
    scene.settle();
    scene.aigit(&scene.dir("a"), &["sync"]);
    assert_eq!(
        scene.on_main("other/src/lib.rs").as_deref(),
        Some("pub fn unrelated() {}\n")
    );
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(reply.contains(HINT), "{reply}");
    scene.write("a", "leaf/src/lib.rs", "pub fn value() -> u32 { 2 }\n");
    scene.aigit(&scene.dir("a"), &["land"]);
    scene.settle();
    scene.aigit(&scene.dir("a"), &["sync"]);
    assert_eq!(
        scene.on_main("leaf/src/lib.rs").as_deref(),
        Some("pub fn value() -> u32 { 2 }\n")
    );
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(!reply.contains(HINT), "{reply}");
}

#[test]
fn changed_cargo_files_on_main_replace_the_cached_graph() {
    let scene = workspace("claude");
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(reply.contains(HINT), "{reply}");
    let cache = cache_file(&scene);
    let read_graph = || serde_json::from_slice::<Value>(&std::fs::read(&cache).unwrap()).unwrap();
    let original = read_graph();

    scene.write("seed", "other/README", "unrelated landing\n");
    scene.aigit(&scene.dir("seed"), &["land"]);
    scene.settle();
    scene.aigit(&scene.dir("a"), &["sync"]);
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(reply.contains(HINT), "{reply}");
    let followed = read_graph();
    assert_ne!(followed["base"], original["base"]);
    assert_eq!(followed["graph"], original["graph"]);

    let manifest = scene.dir("seed").join("app/Cargo.toml");
    let contents = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        format!("{contents}other = {{ path = '../other' }}\n"),
    )
    .unwrap();
    let output = cargo(&scene, "seed", &["generate-lockfile", "--offline"]);
    assert!(output.status.success(), "{output:?}");
    scene.aigit(&scene.dir("seed"), &["land"]);
    scene.settle();
    scene.aigit(&scene.dir("a"), &["sync"]);
    scene.edit(
        "a",
        "a",
        "other/src/lib.rs",
        "pub fn value() -> u32 { 3 }\n",
    );
    let reply = fail(&scene, &["-p", "app"], &["app"]);
    assert!(!reply.contains(HINT), "{reply}");
    assert_ne!(read_graph()["graph"], original["graph"]);
}
