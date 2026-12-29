//! Direct Cargo checks use a build environment. Shell commands can read any
//! inherited variable, so their input digest stays separate even in one round.
use super::shared;
use crate::Result;
use crate::bisect::EvalCtx;
use crate::config::{Config, Mode, TestUnit};
use crate::hash::{push_field, sha256_hex};
use aigit_plugin_kit::diagnostics::build::{self, BuildEnv};
use aigit_plugin_kit::platform::on_path_in;
use std::ffi::OsStr;
use std::path::Path;

pub(crate) struct CargoEnvironment {
    pub vars: BuildEnv,
    pub external: Option<String>,
    digest: String,
}

#[derive(Default)]
pub(super) struct Inputs {
    cargo: Option<CargoEnvironment>,
    script: Option<String>,
}

impl Inputs {
    pub fn round(config: &Config, dir: &Path) -> Result<Self> {
        let mut inputs = Self::default();
        if config.mode != Mode::Off {
            for command in config.fast_commands.values() {
                inputs.include(config, dir, command.trim())?;
            }
        }
        Ok(inputs)
    }

    pub fn single(config: &Config, unit: &TestUnit) -> Result<Self> {
        let mut inputs = Self::default();
        inputs.include(config, &config.dir, &unit.cmd)?;
        Ok(inputs)
    }

    fn include(&mut self, config: &Config, dir: &Path, command: &str) -> Result<()> {
        if shared::plain_cargo_check(command) {
            if self.cargo.is_none() {
                let vars = effective(config, true);
                let external = shared::cargo_config(dir, build::cargo_home(dir, &vars))?;
                let digest = digest(config, &vars, external.as_deref());
                self.cargo = Some(CargoEnvironment {
                    vars,
                    external,
                    digest,
                });
            }
        } else if !command.is_empty() && self.script.is_none() {
            self.script = Some(fingerprint(config));
        }
        Ok(())
    }

    pub fn snapshot(&self) -> String {
        match (&self.cargo, &self.script) {
            (Some(cargo), Some(script)) => {
                sha256_hex(format!("{}:{script}", cargo.digest).as_bytes())
            }
            (Some(cargo), None) => cargo.digest.clone(),
            (None, Some(script)) => script.clone(),
            (None, None) => String::new(),
        }
    }

    pub fn select<'a>(&'a self, ctx: &mut EvalCtx<'a>, unit: &TestUnit) {
        ctx.cargo_env = self
            .cargo
            .as_ref()
            .filter(|_| shared::plain_cargo_check(&unit.cmd));
        ctx.fast_environment = match ctx.cargo_env {
            Some(cargo) => Some(cargo.digest.clone()),
            None => self.script.clone(),
        };
    }
}

// Inherited logging and terminal/session settings belong to the launcher.
// Apply explicit aigit-test.env settings after selection, including RUST_LOG.
fn cargo_variable(key: &OsStr) -> bool {
    let Some(name) = key.to_str() else {
        return false;
    };
    let upper = name.to_ascii_uppercase();
    let name = upper.as_str();
    match name {
        "RUST_LOG" | "RUST_BACKTRACE" | "RUST_LIB_BACKTRACE" | "RUSTUP_LOG" | "CARGO_LOG"
        | "CARGO_TERM_COLOR" | "CARGO_TERM_VERBOSE" | "CARGO_TERM_QUIET" => false,
        "HOME" | "USERPROFILE" | "HOMEDRIVE" | "HOMEPATH" | "SYSTEMROOT" | "WINDIR"
        | "COMSPEC" | "PATHEXT" | "APPDATA" | "LOCALAPPDATA" | "PROGRAMFILES"
        | "PROGRAMFILES(X86)" | "PROGRAMDATA" | "XDG_CONFIG_HOME" | "XDG_CACHE_HOME"
        | "DEVELOPER_DIR" | "INCLUDE" | "LIB" | "LIBPATH" | "CPATH" | "C_INCLUDE_PATH"
        | "CPLUS_INCLUDE_PATH" | "LIBRARY_PATH" | "LD_LIBRARY_PATH" | "DYLD_LIBRARY_PATH"
        | "LD" | "NM" | "RANLIB" | "STRIP" | "CPPFLAGS" | "MAKE" | "MAKEFLAGS"
        | "NUM_JOBS" | "SOURCE_DATE_EPOCH" | "BINDGEN_EXTRA_CLANG_ARGS" | "LIBCLANG_PATH"
        | "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY" | "NO_PROXY" | "SSL_CERT_DIR"
        | "SSL_CERT_FILE" => true,
        _ => {
            build::is_build_input(name)
                || ["HOST_", "TARGET_", "OPENSSL_", "DEP_", "VCPKG_", "SCCACHE_"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
        }
    }
}

pub(super) fn fingerprint(config: &Config) -> String {
    digest(config, &effective(config, false), None)
}

fn effective(config: &Config, cargo: bool) -> BuildEnv {
    let mut env: BuildEnv = std::env::vars_os()
        .filter(|(key, _)| !cargo || cargo_variable(key))
        .collect();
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
    env
}

fn digest(config: &Config, env: &BuildEnv, external: Option<&str>) -> String {
    let mut bytes = Vec::new();
    push_field(&mut bytes, "build-context-v1");
    push_field(&mut bytes, &config.environment);
    push_field(&mut bytes, &config.jobs.to_string());
    if let Some(external) = external {
        push_field(&mut bytes, external);
    }
    for (name, value) in env {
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
    if let Some(path) = env.get(OsStr::new("PATH")) {
        for (name, tool) in [
            ("CARGO", "cargo"),
            ("RUSTC", "rustc"),
            ("CC", "cc"),
            ("CXX", "c++"),
        ] {
            let program = env
                .get(OsStr::new(name))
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
    sha256_hex(&bytes)
}
