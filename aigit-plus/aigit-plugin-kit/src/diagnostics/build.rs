//! Build context shared by test runners and foreground check observations.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, ffi::OsString, path::Path, process::Command};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct System {
    pub os: String,
    pub arch: String,
    kernel: Option<String>,
    cargo: Option<String>,
    rustc: Option<String>,
    host: Option<String>,
    target: Option<String>,
    target_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inputs: Option<String>,
}

fn probe(dir: &Path, vars: &[(String, String)], tool: &str, arg: &str) -> Option<String> {
    let out = Command::new(tool)
        .arg(arg)
        .current_dir(dir)
        .envs(vars.iter().map(|(k, v)| (k, v)))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8(out.stdout).ok()?.trim().to_owned())
}

pub fn system(dir: &Path, vars: &[(String, String)], command: &str) -> System {
    let mut info = System {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        kernel: probe(dir, vars, "uname", "-sr"),
        cargo: None,
        rustc: None,
        host: None,
        target: None,
        target_source: "unknown".into(),
        inputs: None,
    };
    let mut words = command.split_whitespace();
    if words.next() != Some("cargo")
        || command.contains([';', '|', '&', '<', '>', '\n', '`', '$', '\'', '"', '\\'])
    {
        return info;
    }
    let toolchain = words.clone().next().filter(|s| s.starts_with('+'));
    let rustc = vars
        .iter()
        .rev()
        .find(|(key, _)| key == "RUSTC")
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("RUSTC").ok())
        .unwrap_or_else(|| "rustc".into());
    let version = |tool: &str, arg: &str| {
        let out = Command::new(tool)
            .args(toolchain)
            .arg(arg)
            .current_dir(dir)
            .envs(vars.iter().map(|(k, v)| (k, v)))
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        Some(String::from_utf8(out.stdout).ok()?.trim().to_owned())
    };
    info.cargo = version("cargo", "-V");
    info.rustc = version(&rustc, "-vV");
    info.host = info
        .rustc
        .as_ref()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("host: ")))
        .map(str::to_owned);
    let mut targets = Vec::new();
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if word == "--target" {
            targets.extend(words.next());
        } else if let Some(target) = word.strip_prefix("--target=") {
            targets.push(target);
        }
    }
    if let [target] = targets.as_slice() {
        info.target = Some((*target).to_owned());
        info.target_source = "command".into();
    } else if targets.is_empty() {
        info.target = vars
            .iter()
            .rev()
            .find(|(k, _)| k == "CARGO_BUILD_TARGET")
            .map(|(_, v)| v.clone())
            .or_else(|| std::env::var("CARGO_BUILD_TARGET").ok());
        if info.target.is_some() {
            info.target_source = "environment".into();
        } else if !command.contains("--config")
            && !has_cargo_config(dir, vars)
            && info.host.is_some()
        {
            info.target = info.host.clone();
            info.target_source = "default_host".into();
        }
    }
    info.inputs = build_inputs(dir, vars);
    info
}

fn has_cargo_config(dir: &Path, vars: &[(String, String)]) -> bool {
    let has_config =
        |path: &Path| path.join("config").exists() || path.join("config.toml").exists();
    let home = vars
        .iter()
        .rev()
        .find(|(k, _)| k == "CARGO_HOME")
        .map(|(_, v)| dir.join(v))
        .or_else(|| std::env::var_os("CARGO_HOME").map(|v| dir.join(v)))
        .or_else(|| std::env::home_dir().map(|p| p.join(".cargo")));
    home.is_none_or(|p| has_config(&p)) || dir.ancestors().any(|p| has_config(&p.join(".cargo")))
}

impl System {
    /// A label or a host triple alone cannot establish the effective build.
    pub fn is_known(&self) -> bool {
        self.inputs.is_some()
            && self.cargo.is_some()
            && self.rustc.is_some()
            && self.host.is_some()
            && self.target.is_some()
    }

    pub fn matches(&self, other: &Self) -> bool {
        self.is_known() && self == other
    }
}

fn build_inputs(dir: &Path, vars: &[(String, String)]) -> Option<String> {
    let mut env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    env.extend(vars.iter().map(|(k, v)| (k.into(), v.into())));
    let mut bytes = Vec::new();
    for (key, value) in env {
        let name = key.to_string_lossy();
        let relevant = name.starts_with("RUST")
            || name.starts_with("CARGO")
            || name.starts_with("CMAKE")
            || name.starts_with("PKG_CONFIG")
            || [
                "PATH",
                "SDKROOT",
                "MACOSX_DEPLOYMENT_TARGET",
                "CC",
                "CXX",
                "CFLAGS",
                "CXXFLAGS",
                "LDFLAGS",
                "AR",
            ]
            .iter()
            .any(|prefix| name == *prefix || name.starts_with(&format!("{prefix}_")))
            || vars.iter().any(|(key, _)| *key == name);
        if relevant && name != "CARGO_TARGET_DIR" {
            for field in [&key, &value] {
                let field = field.as_encoded_bytes();
                bytes.extend_from_slice(&(field.len() as u64).to_be_bytes());
                bytes.extend_from_slice(field);
            }
        }
    }
    // Cargo resolves these relative to the invocation directory. A target
    // override alone does not make a different Cargo configuration equivalent.
    let home = vars
        .iter()
        .rev()
        .find(|(key, _)| key == "CARGO_HOME")
        .map(|(_, v)| dir.join(v))
        .or_else(|| std::env::var_os("CARGO_HOME").map(|v| dir.join(v)))
        .or_else(|| std::env::home_dir().map(|p| p.join(".cargo")))?;
    for root in dir.ancestors().map(|p| p.join(".cargo")).chain([home]) {
        for name in ["config", "config.toml"] {
            match std::fs::read(root.join(name)) {
                Ok(data) => {
                    bytes.extend_from_slice(&(data.len() as u64).to_be_bytes());
                    bytes.extend(data);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
    }
    Some(crate::hash::sha256_hex(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn proof_requires_matching_platform_target_and_known_build_inputs() {
        let data = json!({"os":"macos", "arch":"aarch64", "kernel":"Darwin",
            "cargo":"cargo 1", "rustc":"rustc 1", "host":"aarch64-apple-darwin",
            "target":"aarch64-apple-darwin", "target_source":"default_host", "inputs":"digest"});
        let local: System = serde_json::from_value(data.clone()).unwrap();
        assert!(local.matches(&local));
        for (key, value) in [
            ("os", json!("linux")),
            ("arch", json!("x86_64")),
            ("target", json!("aarch64-unknown-linux-gnu")),
            ("target", json!(null)),
            ("inputs", json!(null)),
            ("inputs", json!("other")),
        ] {
            let mut different = data.clone();
            different[key] = value;
            let received: System = serde_json::from_value(different).unwrap();
            assert!(!local.matches(&received), "{key}");
        }
    }
}
