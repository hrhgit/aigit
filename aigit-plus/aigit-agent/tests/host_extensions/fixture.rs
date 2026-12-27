//! Compile one fake adapter per isolated scene and script its replies.
use aigit_plugin_kit::testing::isolate_test_env;
use serde_json::Value;
use std::env::consts::EXE_SUFFIX;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn adapter(root: &Path, id: &str) -> PathBuf {
    let binary = root.join(format!("fake adapter{EXE_SUFFIX}"));
    if !binary.exists() {
        let mut cmd = Command::new("rustc");
        isolate_test_env(&mut cmd);
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host_extensions/adapter.rs");
        let status = cmd
            .current_dir(root)
            .arg("--edition=2024")
            .arg(source)
            .arg("-o")
            .arg(&binary)
            .status()
            .unwrap();
        assert!(status.success());
    }
    let program = root
        .join("host bin")
        .join(format!("aigit-agent-{id}{EXE_SUFFIX}"));
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    aigit_plugin_kit::testing::copy_bin(binary, &program);
    program
}

pub fn script(program: &Path, n: usize, mode: &str, response: &Value) {
    fs::write(
        program.with_extension(format!("{n}.out")),
        response.to_string(),
    )
    .unwrap();
    fs::write(program.with_extension(format!("{n}.mode")), mode).unwrap();
}

pub fn recorded(program: &Path, n: usize) -> Value {
    let path = program.with_extension(format!("{n}.in"));
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
