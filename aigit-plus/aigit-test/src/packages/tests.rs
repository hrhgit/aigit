use super::*;
use std::fs;

fn workspace(root: &Path) {
    let package = |name: &str, tables: &str, files: &[(&str, &str)]| {
        let manifest = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n{tables}"
        );
        let manifest = ("Cargo.toml", manifest.as_str());
        for (file, text) in files.iter().chain([&manifest]) {
            let path = root.join("crates").join(name).join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    };
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"3\"\nmembers = [\"crates/*\"]\n",
    )
    .unwrap();
    let main = ("src/main.rs", "fn main() {}");
    let lib = ("src/lib.rs", "");
    package("lib", "", &[lib]);
    package(
        "app",
        "[dependencies]\nlib = { path = \"../lib\" }\n",
        &[main],
    );
    package("kit", "", &[("src/lib.rs", "fn start() { run(\"app\") }")]);
    package(
        "suite",
        "[dev-dependencies]\nkit = { path = \"../kit\" }\n",
        &[lib, ("tests/all.rs", "")],
    );
    package(
        "docs",
        "",
        &[
            lib,
            ("tests/all.rs", "include_str!(\"../../../guide/a.md\")"),
        ],
    );
    // Naming a program outside of tests does not start it, and a fixture's
    // directory is not the repository's.
    let main = ("src/main.rs", "fn main() { list(\"app\") }");
    let fixture = ("tests/all.rs", "write(temp.join(\"guide\"))");
    package("alone", "", &[main, fixture]);
    let git = |args: &[&str]| {
        let out = aigit_plugin_kit::git::command(root).args(args).output();
        assert!(out.unwrap().status.success());
    };
    git(&["init", "-q"]);
}

fn affected(scope: &Scope) -> Vec<(&str, Why, &str)> {
    let rows = scope.affected.iter();
    rows.map(|a| (a.package.as_str(), a.why, a.of.as_str()))
        .collect()
}

#[test]
fn follows_links_started_programs_and_named_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert_eq!(scope(root, &["x".into()]).unwrap(), None);
    workspace(root);
    let of = |paths: &[&str]| {
        let paths: Vec<String> = paths.iter().map(|p| (*p).into()).collect();
        scope(root, &paths).unwrap().unwrap()
    };

    let seen = of(&["crates/lib/src/lib.rs"]);
    assert_eq!(seen.changed, ["lib"]);
    assert_eq!(
        affected(&seen),
        [
            ("app", Why::DependsOn, "lib"),
            ("kit", Why::Starts, "app"),
            ("suite", Why::Starts, "app")
        ]
    );
    assert_eq!(
        affected(&of(&["crates/kit/src/lib.rs"])),
        [("suite", Why::DependsOn, "kit")]
    );
    // Only the package's own tests can notice.
    let seen = of(&["crates/lib/tests/new.rs"]);
    assert_eq!((seen.changed.len(), seen.affected.len()), (1, 0));

    let seen = of(&["guide/a.md"]);
    assert!(seen.changed.is_empty());
    assert_eq!(affected(&seen), [("docs", Why::Reads, "guide/a.md")]);
    assert!(of(&["guide/b.md"]).affected.is_empty());

    let seen = of(&["Cargo.lock", "crates/lib/src/lib.rs"]);
    assert_eq!((seen.changed.len(), seen.affected.len()), (1, 5));
}

#[test]
fn external_test_starts_do_not_spread_to_users_of_the_test_library() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    workspace(root);
    let manifest = root.join("crates/kit/Cargo.toml");
    let mut text = fs::read_to_string(&manifest).unwrap();
    text.push_str("[[test]]\nname = \"external\"\npath = \"../../external/tests/all.rs\"\n");
    fs::write(manifest, text).unwrap();
    fs::create_dir_all(root.join("external/tests")).unwrap();
    fs::write(
        root.join("external/tests/all.rs"),
        r#"#[test] fn starts() { std::process::Command::new("alone").status().unwrap(); }"#,
    )
    .unwrap();

    let seen = scope(root, &["crates/alone/src/main.rs".into()])
        .unwrap()
        .unwrap();
    assert_eq!(affected(&seen), [("kit", Why::Starts, "alone")]);
}
