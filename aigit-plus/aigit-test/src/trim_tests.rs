use super::*;
use std::process::Command;

fn cargo(root: &Path, args: &[&str]) -> String {
    let out = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args(args)
        .args(["--offline", "--target-dir", "target"])
        .current_dir(root)
        .env("CARGO_TERM_COLOR", "never")
        .env_remove("RUSTFLAGS")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{text}");
    text
}

fn compiled(output: &str) -> Vec<&str> {
    let mut names: Vec<_> = output
        .lines()
        .filter_map(|l| {
            let line = l.trim();
            line.strip_prefix("Compiling ")
                .or_else(|| line.strip_prefix("Checking "))?
                .split(' ')
                .next()
        })
        .collect();
    names.sort_unstable();
    names
}

/// `app` 用 `mid`，`mid` 用 `low`，另有不相干的 `other`。
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let write = |path: &str, text: &str| {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    let package = |name: &str, rest: &str| {
        let head = "version = \"0.1.0\"\nedition = \"2021\"\n";
        let text = format!("[package]\nname = \"{name}\"\n{head}{rest}");
        write(&format!("{name}/Cargo.toml"), &text);
    };
    write(
        "Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"app\", \"mid\", \"low\", \"other\"]\n",
    );
    package("low", "[features]\na = []\nb = []\nc = []\nd = []\n");
    package(
        "mid",
        "[dependencies]\nlow = { path = \"../low\" }\n[features]\na = [\"low/a\"]\n",
    );
    package(
        "app",
        "[dependencies]\nmid = { path = \"../mid\" }\n[features]\na = [\"mid/a\"]\n",
    );
    package("other", "");
    write("low/src/lib.rs", "pub fn n() -> u8 { 1 }\n");
    write("mid/src/lib.rs", "pub fn n() -> u8 { low::n() }\n");
    write(
        "app/src/main.rs",
        "fn main() { println!(\"{}\", mid::n()) }\n",
    );
    write("other/src/lib.rs", "");
    dir
}

/// 把编好的各份连同源码一起挪到 `hours` 小时前，先后不变。
fn age(root: &Path, hours: u64) {
    fn walk(dir: &Path, back: Duration) {
        for path in files(dir) {
            if path.is_dir() {
                walk(&path, back);
            } else if let Some(at) = modified(&path) {
                let file = fs::File::options().append(true).open(&path).unwrap();
                file.set_modified(at - back).unwrap();
            }
        }
    }
    walk(root, Duration::from_secs(hours * 3600));
}

fn run(root: &Path, dry_run: bool) -> Trimmed {
    trim(root, &root.join("target"), dry_run)
}

#[test]
fn only_what_cargo_would_rebuild_anyway_is_removed() {
    let dir = workspace();
    let root = dir.path();
    cargo(root, &["build", "--workspace"]);
    age(root, 2);
    assert_eq!(compiled(&cargo(root, &["build", "--workspace"])), [""; 0]);
    assert_eq!(
        run(root, false),
        Trimmed {
            kept: 4,
            ..Trimmed::default()
        }
    );

    fs::write(root.join("low/src/lib.rs"), "pub fn n() -> u8 { 2 }\n").unwrap();
    let plan = run(root, true);
    assert_eq!((plan.outdated, plan.surplus, plan.kept), (3, 0, 1));
    assert!(plan.bytes > 0);
    assert_eq!(run(root, false), plan, "a dry run must not touch anything");
    assert_eq!(
        run(root, false),
        Trimmed {
            kept: 1,
            ..Trimmed::default()
        }
    );

    assert_eq!(
        compiled(&cargo(root, &["build", "--workspace"])),
        ["app", "low", "mid"]
    );
    let app = root
        .join("target/debug")
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(Command::new(app).output().unwrap().stdout, b"2\n");
}

#[test]
fn recent_results_stay_and_only_the_latest_variants_are_kept() {
    let dir = workspace();
    let root = dir.path();
    let build = |feature: &str| cargo(root, &["build", "-p", "low", "--features", feature]);
    for feature in ["a", "b", "c", "d"] {
        build(feature);
    }
    assert_eq!(run(root, false).surplus, 0);
    age(root, 2);
    let done = run(root, false);
    assert_eq!((done.outdated, done.surplus, done.kept), (0, 1, 3));
    for feature in ["b", "c", "d"] {
        assert_eq!(compiled(&build(feature)), [""; 0]);
    }
    assert_eq!(compiled(&build("a")), ["low"]);

    fs::write(root.join("low/src/lib.rs"), "pub fn n() -> u8 { 3 }\n").unwrap();
    let done = run(root, false);
    assert_eq!(
        (done.outdated, done.kept),
        (3, 1),
        "just built may be in use"
    );
}

#[test]
fn rebuilding_the_dependency_first_still_invalidates_old_consumers() {
    let dir = workspace();
    let root = dir.path();
    cargo(root, &["build", "-p", "app"]);
    age(root, 2);
    fs::write(root.join("low/src/lib.rs"), "pub fn n() -> u8 { 2 }").unwrap();
    assert_eq!(compiled(&cargo(root, &["build", "-p", "low"])), ["low"]);
    let done = run(root, false);
    assert_eq!((done.outdated, done.kept), (2, 1));
    assert_eq!(
        compiled(&cargo(root, &["build", "-p", "app"])),
        ["app", "mid"]
    );
}

#[test]
fn excluded_path_dependencies_are_not_workspace_members() {
    let dir = workspace();
    let root = dir.path();
    let manifest = root.join("Cargo.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    fs::write(
        manifest,
        original.replace(", \"low\"", "") + "exclude = [\"low\"]\n",
    )
    .unwrap();
    cargo(root, &["build", "-p", "app"]);
    age(root, 2);
    fs::write(root.join("low/src/lib.rs"), "pub fn n() -> u8 { 2 }").unwrap();
    run(root, false);
    assert!(
        root.join("target/debug/build/low")
            .read_dir()
            .unwrap()
            .next()
            .is_some()
    );
}

#[test]
fn only_the_consumers_of_the_changed_feature_rebuild() {
    let dir = workspace();
    let root = dir.path();
    fs::write(
        root.join("low/src/lib.rs"),
        "#[cfg(feature = \"a\")] mod extra; pub fn n() -> u8 { 1 }",
    )
    .unwrap();
    let extra = root.join("low/src/extra.rs");
    fs::write(&extra, "").unwrap();
    let plain = ["build", "-p", "app"];
    let enabled = ["build", "-p", "app", "--features", "a"];
    cargo(root, &plain);
    cargo(root, &enabled);
    age(root, 2);
    fs::write(extra, "pub fn extra() {}").unwrap();
    let done = run(root, false);
    assert_eq!((done.outdated, done.kept), (3, 3));
    assert!(compiled(&cargo(root, &plain)).is_empty());
    assert_eq!(compiled(&cargo(root, &enabled)), ["app", "low", "mid"]);
}

#[test]
fn changing_a_build_script_invalidates_its_consumers_only() {
    let dir = workspace();
    let root = dir.path();
    let script = root.join("low/build.rs");
    fs::write(&script, "fn main() {}").unwrap();
    let args = ["build", "--workspace"];
    cargo(root, &args);
    age(root, 2);
    fs::write(
        script,
        "fn main() { println!(\"cargo:rerun-if-changed=build.rs\"); }",
    )
    .unwrap();
    let done = run(root, false);
    assert_eq!((done.outdated, done.kept), (4, 1));
    assert_eq!(compiled(&cargo(root, &args)), ["app", "low", "mid"]);
}

#[test]
fn check_and_build_keep_separate_sets() {
    let dir = workspace();
    let root = dir.path();
    for command in ["check", "build"] {
        for feature in ["a", "b", "c"] {
            cargo(root, &[command, "-p", "low", "--features", feature]);
        }
    }
    age(root, 2);
    let done = run(root, false);
    assert_eq!((done.surplus, done.kept), (0, 6));
    for command in ["check", "build"] {
        for feature in ["a", "b", "c"] {
            assert!(
                compiled(&cargo(root, &[command, "-p", "low", "--features", feature])).is_empty()
            );
        }
    }
}

#[test]
fn a_running_cargo_keeps_everything() {
    let dir = workspace();
    let root = dir.path();
    cargo(root, &["build", "-p", "low"]);
    age(root, 2);
    fs::write(root.join("low/src/lib.rs"), "").unwrap();
    let lock = fsutil::try_lock_exclusive(&root.join("target/debug").join(LOCK))
        .unwrap()
        .expect("the lock Cargo takes while building");
    assert_eq!(run(root, false), Trimmed::default());
    drop(lock);
    assert_eq!(run(root, false).outdated, 1);
}

#[test]
fn unknown_layouts_and_foreign_packages_are_left_alone() {
    let dir = workspace();
    let root = dir.path();
    cargo(root, &["build", "-p", "low"]);
    age(root, 2);
    fs::write(root.join("low/src/lib.rs"), "").unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let from_elsewhere = trim(elsewhere.path(), &root.join("target"), false);
    assert_eq!(from_elsewhere, Trimmed::default());
    fs::rename(
        root.join("target/debug/build"),
        root.join("target/debug/deps2"),
    )
    .unwrap();
    assert_eq!(run(root, false), Trimmed::default());
}

#[test]
fn escaped_spaces_stay_in_one_path() {
    let line = r"/t/x.d: src/lib.rs src/a\ b.rs src/c.rs";
    let paths = ["src/lib.rs", "src/a b.rs", "src/c.rs"].map(str::to_owned);
    assert_eq!(parse_rule(line).unwrap(), paths);
}
