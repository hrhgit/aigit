//! Direct Cargo checks use a build environment. Shell commands can read any
//! inherited variable, so their input digest stays separate even in one round.
use super::shared;
use crate::Result;
use crate::bisect::EvalCtx;
use crate::config::{Config, Mode, TestUnit};
use crate::hash::{push_field, sha256_hex};
use aigit_diagnostics_kit::build::{self, BuildEnv};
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

// build.rs and env! can depend on arbitrary names. Strip only known launcher
// settings from inherited Cargo inputs, before applying aigit-test.env.
const LAUNCHER_VARS: &[&str] = &[
    "RUST_LOG",
    "RUST_BACKTRACE",
    "RUST_LIB_BACKTRACE",
    "RUSTUP_LOG",
    "CARGO_LOG",
    "CARGO_TERM_COLOR",
    "CARGO_TERM_VERBOSE",
    "CARGO_TERM_QUIET",
    "CARGO_TERM_PROGRESS_WHEN",
    "CARGO_TERM_PROGRESS_WIDTH",
    "PWD",
    "OLDPWD",
    "SHLVL",
    "_",
    "TERM",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "TERM_SESSION_ID",
    "COLORTERM",
    "COLUMNS",
    "LINES",
    "NO_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "PAGER",
    "GIT_PAGER",
    "GH_PAGER",
    "STARSHIP_SESSION_KEY",
    "STARSHIP_SHELL",
    "ZSH_TMUX_AUTOSTART",
    "ZSH_TMUX_AUTOSTARTED",
    "AIGIT_INSTALL_ROOT",
    "CLAUDE_SESSION_ID",
    "CODEX_SESSION_ID",
    "CODEX_TOOL_CALL_ID",
    "CODEX_APP_TOOLS_PIPE_PATH",
    "CODEX_MCP_PARENT_BINDING",
    "CODEX_MCP_PARENT_PID",
    "CODEX_TASK_WORKSPACE_VERIFYING_IDENTITY",
    "BROWSER_USE_ACCESS_EXECUTOR_ID",
    "BROWSER_USE_ACCESS_PIPE_PATH",
    "BROWSER_USE_ACCESS_VERIFYING_IDENTITY",
];

pub(super) fn fingerprint(config: &Config) -> String {
    digest(config, &effective(config, false), None)
}

// Opt-in for a repository whose editor and login service have different
// environments. Project-specific inputs can still be supplied by config.env.
fn build_variable(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let name = name.to_ascii_uppercase();
    build::is_build_input(&name)
        || name.starts_with("AIGIT_BUILD_")
        || matches!(
            name.as_str(),
            "HOME"
                | "USERPROFILE"
                | "APPDATA"
                | "LOCALAPPDATA"
                | "SYSTEMROOT"
                | "WINDIR"
                | "COMSPEC"
                | "PATHEXT"
                | "INCLUDE"
                | "LIB"
                | "LIBPATH"
                | "DEVELOPER_DIR"
                | "SSH_AUTH_SOCK"
                | "HTTP_PROXY"
                | "HTTPS_PROXY"
                | "NO_PROXY"
                | "ALL_PROXY"
                | "SSL_CERT_DIR"
                | "SSL_CERT_FILE"
        )
}

fn effective(config: &Config, cargo: bool) -> BuildEnv {
    // Let Command apply the platform's environment key rules without spawning it.
    let mut child = crate::platform::shell_command("");
    let isolated = cargo && config.isolate_fast_cargo;
    child
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| !isolated || build_variable(name)));
    if cargo {
        for name in LAUNCHER_VARS {
            child.env_remove(name);
        }
    }
    for (name, value) in &config.env {
        child.env(name, value);
    }
    aigit_plugin_kit::test_env::isolate_test_env(&mut child);
    // The runner and aigit-run replace or clear these for every fast command.
    for name in [
        "TMPDIR",
        "TMP",
        "TEMP",
        "CARGO_TARGET_DIR",
        "AIGIT_TEST_COMMIT",
        "AIGIT_TEST_BLOCK",
        "AIGIT_TEST_JOBS",
        "AIGIT_TEST_CLEAN",
        crate::launch::PARENT_ENV,
    ] {
        child.env_remove(name);
    }
    child
        .get_envs()
        .filter_map(|(name, value)| Some((name.to_owned(), value?.to_owned())))
        .collect()
}

fn digest(config: &Config, env: &BuildEnv, external: Option<&str>) -> String {
    let mut bytes = Vec::new();
    push_field(&mut bytes, "build-context-v2");
    push_field(&mut bytes, &config.environment);
    push_field(&mut bytes, &config.jobs.to_string());
    if let Some(external) = external {
        push_field(&mut bytes, external);
    }
    for (name, value) in env {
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
