//! Reading and writing git configuration values, and resolving author identity.
use super::{Git, Ident};
use crate::error::{Result, err};
use crate::inside::Inside;
use crate::platform;
use std::time::Duration;

impl Git {
    pub fn config(&self, key: &str) -> Result<Option<String>> {
        if let Some(values) = self.inside(|lib| lib.config(key)) {
            let last = values.last().map(|value| value.trim().to_string());
            return Ok(last.filter(|value| !value.is_empty()));
        }
        let out = self.exec(&["config", "--get", key], &[], None)?;
        match out.code {
            0 => Ok(Some(out.stdout.trim().to_string()).filter(|v| !v.is_empty())),
            1 => Ok(None),
            _ => err(
                "git",
                format!("git config --get {key} 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// The raw last value of `key` without trimming whitespace or line breaks,
    /// so callers that forbid line breaks see them as configured.
    pub fn config_raw(&self, key: &str) -> Result<Option<String>> {
        if let Some(values) = self.inside(|lib| lib.config(key)) {
            return Ok(values.into_iter().last());
        }
        let out = self.exec(&["config", "--get", "-z", key], &[], None)?;
        match out.code {
            0 => Ok(Some(
                out.stdout
                    .strip_suffix('\0')
                    .unwrap_or(&out.stdout)
                    .to_string(),
            )),
            1 => Ok(None),
            _ => err(
                "git",
                format!("git config --get {key} 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// A boolean git setting; anything other than the standard git literals
    /// (or an unset/unreadable key) falls back to `default`.
    pub fn config_bool(&self, key: &str, default: bool) -> bool {
        let set = self.config(key).ok().flatten().unwrap_or_default();
        match set.to_ascii_lowercase().as_str() {
            "false" | "no" | "off" | "0" => false,
            "true" | "yes" | "on" | "1" => true,
            _ => default,
        }
    }

    /// A non-negative duration in seconds from git config; falls back to `default`.
    pub fn config_secs(&self, key: &str, default: u64) -> Duration {
        let set = self.config(key).ok().flatten();
        Duration::from_secs(set.and_then(|v| v.parse().ok()).unwrap_or(default))
    }

    /// Every value of a key that may be set several times, in the order git reads them.
    pub fn config_all(&self, key: &str) -> Result<Vec<String>> {
        let tidy = |values: Vec<String>| {
            let values = values.into_iter().map(|value| value.trim().to_string());
            values.filter(|value| !value.is_empty()).collect()
        };
        if let Some(values) = self.inside(|lib| lib.config(key)) {
            return Ok(tidy(values));
        }
        let out = self.exec(&["config", "--get-all", "-z", key], &[], None)?;
        match out.code {
            0 => Ok(tidy(out.stdout.split('\0').map(str::to_string).collect())),
            1 => Ok(vec![]),
            _ => err(
                "git",
                format!("git config --get-all {key} 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// Every value of `key` set in the repository's local config file only.
    pub fn config_local_all(&self, key: &str) -> Result<Vec<String>> {
        let out = self.exec(&["config", "--local", "--get-all", "-z", key], &[], None)?;
        match out.code {
            0 => Ok(out
                .stdout
                .split('\0')
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .collect()),
            1 => Ok(vec![]),
            _ => err(
                "git",
                format!(
                    "git config --local --get-all {key} 失败：{}",
                    out.stderr.trim()
                ),
            ),
        }
    }

    /// Set a repository config key and drop the cached library snapshot so
    /// subsequent reads see the updated value.
    pub fn config_set(&self, key: &str, value: &str) -> Result<()> {
        self.run(&["config", key, value])?;
        self.rest();
        Ok(())
    }

    /// Set a key in local repository config and drop cached config state.
    pub fn config_local_set(&self, key: &str, value: &str) -> Result<()> {
        self.run(&["config", "--local", key, value])?;
        self.rest();
        Ok(())
    }

    /// Append a multi-valued key in local repository config and drop cached config state.
    pub fn config_local_add(&self, key: &str, value: &str) -> Result<()> {
        self.run(&["config", "--local", "--add", key, value])?;
        self.rest();
        Ok(())
    }

    /// Unset all matching entries for `key` in local repository config and drop cached config state.
    pub fn config_local_unset_all(&self, key: &str, value_pattern: Option<&str>) -> Result<()> {
        match value_pattern {
            Some(pattern) => self.run(&["config", "--local", "--unset-all", key, pattern])?,
            None => self.run(&["config", "--local", "--unset-all", key])?,
        };
        self.rest();
        Ok(())
    }

    /// Query matching `(key, Option<value>)` pairs using `git config --null --get-regexp`.
    pub(super) fn config_regexp(&self, pattern: &str) -> Result<Vec<(String, Option<String>)>> {
        let out = self.exec(&["config", "--null", "--get-regexp", pattern], &[], None)?;
        match out.code {
            0 => Ok(parse_null_config(&out.stdout)),
            1 => Ok(vec![]),
            _ => err(
                "git",
                format!("git config --get-regexp 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// The name recorded on versions: configured, or the login name. Never verified.
    pub fn ident(&self) -> Ident {
        const KEYS: [&str; 4] = ["aigit.name", "aigit.email", "user.name", "user.email"];
        let inside = |lib: &Inside| {
            let mut found = vec![];
            for key in KEYS {
                let values = lib.config(key)?;
                found.extend(
                    values
                        .into_iter()
                        .map(|value| (key.to_string(), Some(value))),
                );
            }
            Some(found)
        };
        // Every value of the four, with its key, in the order git reads them.
        let found = self.inside(inside).unwrap_or_else(|| {
            let wanted = r"^(aigit|user)\.(name|email)$";
            self.config_regexp(wanted).unwrap_or_default()
        });
        let get = |key: &str| {
            // Where a key is set more than once the last one counts.
            found
                .iter()
                .filter_map(|(k, v)| {
                    (k.eq_ignore_ascii_case(key))
                        .then(|| v.as_deref().map(str::trim).filter(|s| !s.is_empty()))
                        .flatten()
                        .map(str::to_string)
                })
                .next_back()
        };
        let name = get("aigit.name")
            .or_else(|| get("user.name"))
            .or_else(platform::username)
            .unwrap_or_else(|| "unknown".to_string());
        let email = get("aigit.email")
            .or_else(|| get("user.email"))
            .unwrap_or_else(|| {
                let local: String = name
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c))
                    .collect();
                format!(
                    "{}@aigit.local",
                    if local.is_empty() { "unknown" } else { &local }
                )
            });
        Ident { name, email }
    }
}

pub(super) fn parse_null_config(stdout: &str) -> Vec<(String, Option<String>)> {
    let trimmed = stdout.strip_suffix('\0').unwrap_or(stdout);
    if trimmed.is_empty() {
        return vec![];
    }
    trimmed
        .split('\0')
        .map(|entry| match entry.split_once('\n') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (entry.to_string(), None),
        })
        .collect()
}
