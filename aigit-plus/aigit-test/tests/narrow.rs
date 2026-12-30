//! What a wide request really runs.

use crate::common::{Lab, RunOut};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

struct Scene {
    lab: Lab,
    dir: PathBuf,
    cargo: String,
    log: PathBuf,
}

/// `two` links `one`, `alone` has nothing to do with them. A stand-in for
/// Cargo writes down what it was asked to test.
fn scene(name: &str) -> Scene {
    let lab = Lab::new(name);
    let dir = lab.connect("narrow");
    lab.write(
        &dir,
        "Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = [\"p/*\"]\n",
    );
    for (name, tables) in [
        ("one", ""),
        ("two", "[dependencies]\none.path = \"../one\"\n"),
        ("alone", ""),
    ] {
        let manifest = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n{tables}"
        );
        lab.write(&dir, &format!("p/{name}/Cargo.toml"), &manifest);
        lab.write(&dir, &format!("p/{name}/src/lib.rs"), "");
    }
    lab.land_file(&dir, "guide.md", "");
    let log = lab.root.join("asked");
    let cargo = lab.root.join("stand-in/cargo");
    fs::create_dir_all(cargo.parent().unwrap()).unwrap();
    let script = format!("#!/bin/sh\necho \"$@\" >> '{}'\n", log.display());
    fs::write(&cargo, script).unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    Scene {
        lab,
        dir,
        cargo: cargo.to_string_lossy().into_owned(),
        log,
    }
}

impl Scene {
    fn exec(&self, options: &[&str], line: &str) -> RunOut {
        let mut args = vec!["test", "exec"];
        args.extend(options);
        args.extend(["--", &self.cargo]);
        args.extend(line.split(' '));
        // This test may itself be run by `exec`, which decides for all below it.
        let outermost = [("AIGIT_TEST_PARENT_JOB", "")];
        self.lab.aigit_raw(&self.dir, &args, &outermost, None)
    }

    /// What ran, and what the caller was told.
    fn ran(&self, options: &[&str], line: &str) -> (String, Value) {
        let _ = fs::remove_file(&self.log);
        let options = [&["--json"], options].concat();
        let run = self.exec(&options, line);
        assert_eq!(run.code, 0, "{line}: {run:?}");
        let ran = fs::read_to_string(&self.log).unwrap_or_default();
        (
            ran.trim().to_owned(),
            serde_json::from_str(&run.out).unwrap(),
        )
    }

    fn receipt(&self) -> Value {
        let git_dir = self
            .lab
            .git(&self.dir, &["rev-parse", "--absolute-git-dir"]);
        let file = Path::new(git_dir.trim()).join("aigit-test-exec.json");
        fs::read(file).map_or(Value::Null, |bytes| serde_json::from_slice(&bytes).unwrap())
    }
}

#[test]
fn a_wide_request_runs_the_changed_packages_and_says_what_it_left_out() {
    let scene = scene("narrow-wide");
    scene
        .lab
        .write(&scene.dir, "p/one/src/lib.rs", "// changed");

    let (ran, said) = scene.ran(&[], "test --workspace --offline -- --nocapture");
    assert_eq!(ran, "test -p one --offline -- --nocapture");
    assert_eq!(said["passed"], true, "{said}");
    let cut = &said["narrowed"];
    assert_eq!(cut["tested"], json!(["one"]), "{said}");
    assert_eq!(cut["left"][0]["package"], "two", "{said}");
    assert_eq!(cut["unrelated"], json!(["alone"]), "{said}");
    let receipt = scene.receipt();
    assert_eq!(receipt["asked"][2], "--workspace", "{receipt}");
    assert_eq!(receipt["ran"][3], "one", "{receipt}");
    let text = scene.exec(&[], "test");
    assert!(
        text.err.trim_end().ends_with("--full \"<理由>\"。"),
        "{text:?}"
    );

    // Named, so there may be a reason for an affected one. Not for the other.
    let (ran, said) = scene.ran(&[], "test -p two");
    assert_eq!(
        (ran.as_str(), &said["narrowed"]),
        ("test -p two", &Value::Null)
    );
    let (ran, said) = scene.ran(&[], "test -p alone");
    assert_eq!((ran.as_str(), &said["passed"]), ("", &Value::Null));
    assert_eq!(said["narrowed"]["changed"], json!(["one"]), "{said}");
    assert_eq!(scene.receipt()["ran"], Value::Null);
}

#[test]
fn what_is_smaller_unreadable_explained_or_switched_off_runs_as_asked() {
    let scene = scene("narrow-as-asked");
    scene
        .lab
        .write(&scene.dir, "p/one/src/lib.rs", "// changed");
    let same = |options: &[&str], line: &str| {
        let (ran, said) = scene.ran(options, line);
        assert_eq!(ran, line);
        assert_eq!(said["narrowed"], Value::Null, "{said}");
    };
    same(&[], "test -p alone some::name");
    same(&[], "nextest run --workspace");
    same(&[], "check --workspace");
    same(&["--full", "复现主干上的失败"], "test --workspace");
    assert_eq!(scene.exec(&["--full", " "], "test").code, 2);
    // Affects every package alike.
    scene.lab.write(&scene.dir, "p/one/src/lib.rs", "");
    scene.lab.write(&scene.dir, "Cargo.lock", "version = 4\n");
    same(&[], "test --workspace");
    fs::remove_file(scene.dir.join("Cargo.lock")).unwrap();

    scene.lab.write(&scene.dir, "guide.md", "more");
    let (ran, said) = scene.ran(&[], "test --workspace");
    assert_eq!((ran.as_str(), &said["passed"]), ("", &Value::Null));
    assert_eq!(said["narrowed"]["changed"], json!([]), "{said}");
    scene.lab.config("aigit-test.narrow", "false");
    same(&[], "test --workspace");
    assert_eq!(scene.receipt()["ran"], Value::Null);
}
