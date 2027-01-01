use crate::common::Lab;
use serde_json::{Value, json};
use std::path::Path;

fn ask(lab: &Lab, dir: &Path, req: Value) -> Value {
    let out = lab.aigit_raw(
        dir,
        &["test", "cause", "--json"],
        &[],
        Some(&req.to_string()),
    );
    assert_eq!(out.code, 0, "{out:?}");
    out.json
}
fn check(lab: &Lab, dir: &Path, cmd: &str, output: &str) -> Value {
    let start = ask(lab, dir, json!({"v":1,"command":cmd}));
    assert!(start["sample"].is_object(), "{start}");
    ask(
        lab,
        dir,
        json!({"v":1,"command":cmd,"sample":start["sample"],"output":output}),
    )
}
#[test]
fn go_tests_build_and_landed_dependency() {
    let lab = Lab::new("cause-go");
    let seed = lab.connect("seed");
    lab.write(&seed, "go.mod", "module example.org/m\n\ngo 1.23\n");
    for p in ["leaf", "other"] {
        lab.write(&seed, &format!("{p}/p.go"), "package p\n");
    }
    lab.land_file(
        &seed,
        "top/p.go",
        "package top\nimport _ \"example.org/m/leaf\"\n",
    );
    let work = lab.connect("work");
    lab.write(&work, "other/p.go", "package p\nvar X int\n");
    lab.aigit_ok(&work, &["publish"]);
    let failed = r#"{"Action":"start","Package":"example.org/m/top"}
{"Action":"fail","Package":"example.org/m/top","Test":"TestX"}
{"Action":"fail","Package":"example.org/m/top"}"#;
    let test = "go test -json ./top";
    assert_eq!(check(&lab, &work, test, failed)["cause"], "disjoint");
    let build = r#"{"Action":"build-fail","ImportPath":"example.org/m/leaf"}"#;
    assert_eq!(
        check(&lab, &work, "go build -json ./top", build)["cause"],
        "disjoint"
    );
    let partial = format!(
        "{failed}\n{}",
        build
            .replace("build-fail", "build-output")
            .replace("leaf", "other")
    );
    assert_eq!(check(&lab, &work, test, &partial)["cause"], "unknown");
    let mixed = format!("{failed}\n{}", build.replace("leaf", "other"));
    assert_eq!(check(&lab, &work, test, &mixed)["cause"], "unknown");
    assert_eq!(
        check(&lab, &work, test, &failed[..failed.rfind('\n').unwrap()])["cause"],
        "unknown"
    );
    // Go emits compiler events on stderr and test events on stdout.
    lab.land_file(
        &seed,
        "top/p_test.go",
        "package top\nimport \"testing\"\nfunc TestFail(t *testing.T){ t.Fail() }\n",
    );
    let clean = lab.connect("real");
    let run = |args: &[&str]| {
        let out = std::process::Command::new("go")
            .args(args)
            .current_dir(&clean)
            .output()
            .unwrap();
        assert!(!out.status.success());
        String::from_utf8([out.stderr, out.stdout].concat()).unwrap()
    };
    assert_eq!(
        check(&lab, &clean, test, &run(&["test", "-json", "./top"]))["cause"],
        "disjoint"
    );
    lab.land_file(&seed, "leaf/p.go", "package p\nvar Bad = Missing\n");
    lab.aigit_ok(&clean, &["merge"]);
    let actual = run(&["build", "-json", "./top"]);
    assert_eq!(
        check(&lab, &clean, "go build -json ./top", &actual)["cause"],
        "disjoint",
        "{actual}"
    );
    lab.aigit_ok(&work, &["merge"]);
    let start = ask(&lab, &work, json!({"v":1,"command":test}));
    lab.land_file(&work, "leaf/p.go", "package p\nvar Y int\n");
    assert_eq!(
        ask(
            &lab,
            &work,
            json!({"v":1,"command":test,"sample":start["sample"],"output":failed})
        )["cause"],
        "unknown"
    );
    assert_eq!(check(&lab, &work, test, failed)["cause"], "unknown");
}
#[test]
fn cargo_real_errors_and_interface_location() {
    let lab = Lab::new("cause-cargo");
    let seed = lab.connect("seed");
    lab.write(
        &seed,
        "Cargo.toml",
        "[workspace]\nmembers=['app','other']\nresolver='2'\n",
    );
    for p in ["app", "other"] {
        lab.write(
            &seed,
            &format!("{p}/Cargo.toml"),
            &format!("[package]\nname='{p}'\nversion='0.1.0'\nedition='2021'\n"),
        );
        lab.write(&seed, &format!("{p}/src/lib.rs"), "pub fn f() {}\n");
    }
    let cargo = |dir: &Path, args: &[&str]| {
        std::process::Command::new("cargo")
            .current_dir(dir)
            .args(args)
            .env("CARGO_TARGET_DIR", lab.root.join("build"))
            .output()
            .unwrap()
    };
    assert!(
        cargo(&seed, &["generate-lockfile", "--offline"])
            .status
            .success()
    );
    lab.land_file(
        &seed,
        "app/src/lib.rs",
        "pub fn f() {}\npub fn caller(){ f(); }\n",
    );
    let bad = lab.land_file(
        &seed,
        "app/src/lib.rs",
        "pub fn f(_:i32) {}\npub fn caller(){ f(); }\n",
    );
    let work = lab.connect("work");
    lab.write(&work, "other/src/lib.rs", "pub fn x(){}\n");
    lab.aigit_ok(&work, &["publish"]);
    let cmd = "cargo check --message-format=json";
    let output = cargo(&work, &["check", "--message-format=json"]);
    assert!(!output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let answer = check(&lab, &work, cmd, &text);
    assert_eq!(answer["cause"], "disjoint", "{answer} {text}");
    assert_eq!(answer["interface"]["commit"], bad, "{answer}");
    let wrong_line = text.replace("pub fn f(_:i32)", "pub fn different(_:i32)");
    assert!(check(&lab, &work, cmd, &wrong_line)["interface"].is_null());
    assert_eq!(
        check(&lab, &work, cmd, &text[..text.rfind('{').unwrap()])["cause"],
        "unknown"
    );
    lab.write(
        &work,
        "app/src/lib.rs",
        "pub fn f(_:i32) {}\npub fn main(){ f(); }\n",
    );
    lab.aigit_ok(&work, &["publish"]);
    assert_eq!(check(&lab, &work, cmd, &text)["cause"], "unknown");
    // A change elsewhere in the same package rules out graph exclusion. The
    // queued review can still establish exactly the same error on main.
    lab.config("aigit-test.fastCmd", cmd);
    lab.config("aigit-test.runner", "0123456789abcdef0123456789abcdef");
    lab.write(
        &work,
        "app/src/lib.rs",
        "pub fn f(_:i32) {}\npub fn caller(){ f(); }\npub fn unrelated(){}\n",
    );
    lab.aigit_ok(&work, &["publish"]);
    let result = check(&lab, &work, cmd, &text);
    assert_eq!(result["cause"], "inherited", "{result}");
    assert_eq!(result["commits"], json!([bad]));
}
