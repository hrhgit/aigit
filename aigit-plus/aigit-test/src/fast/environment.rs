//! Hash the local build inputs, including inherited settings. The runner's
//! shared environment label alone cannot distinguish local compiler flags.
use crate::config::Config;
use crate::hash::push_field;
use aigit_plugin_kit::platform::on_path_in;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

pub(super) fn fingerprint(config: &Config) -> String {
    let mut env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    for (name, value) in &config.env {
        env.insert(name.into(), value.into());
    }
    let mut child = crate::platform::shell_command("");
    aigit_plugin_kit::testing::isolate_test_env(&mut child);
    for (name, value) in child.get_envs() {
        if value.is_none() {
            env.remove(name);
        }
    }
    let mut bytes = Vec::new();
    push_field(&mut bytes, "build-context-v1");
    push_field(&mut bytes, &config.environment);
    push_field(&mut bytes, &config.jobs.to_string());
    for (name, value) in &env {
        let key = name.to_string_lossy();
        // The runner replaces these or they identify the requesting session.
        if matches!(
            key.as_ref(),
            "PWD"
                | "OLDPWD"
                | "SHLVL"
                | "_"
                | "TMPDIR"
                | "TMP"
                | "TEMP"
                | "CARGO_TARGET_DIR"
                | "AIGIT_TEST_COMMIT"
                | "AIGIT_TEST_BLOCK"
                | "AIGIT_TEST_JOBS"
                | "AIGIT_TEST_CLEAN"
                | crate::schedule::PARENT_ENV
                | "CODEX_THREAD_ID"
                | "CLAUDE_SESSION_ID"
        ) {
            continue;
        }
        for field in [name, value] {
            let raw = field.as_encoded_bytes();
            bytes.extend_from_slice(&(raw.len() as u64).to_be_bytes());
            bytes.extend_from_slice(raw);
        }
    }
    // An in-place compiler upgrade can keep both PATH and RUSTC unchanged.
    if let Some(path) = env.get(std::ffi::OsStr::new("PATH")) {
        for (name, tool) in [
            ("CARGO", "cargo"),
            ("RUSTC", "rustc"),
            ("CC", "cc"),
            ("CXX", "c++"),
        ] {
            let program = env
                .get(std::ffi::OsStr::new(name))
                .and_then(|v| v.to_str())
                .unwrap_or(tool);
            let file = if Path::new(program).is_absolute() {
                Some(Path::new(program).to_owned())
            } else {
                on_path_in(program, path)
            };
            push_field(&mut bytes, program);
            if let Some(file) = file
                && let Ok(info) = file.metadata()
            {
                push_field(&mut bytes, &file.to_string_lossy());
                push_field(&mut bytes, &format!("{}:{:?}", info.len(), info.modified()));
            }
        }
    }
    crate::hash::sha256_hex(&bytes)
}
